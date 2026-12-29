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
//!
//! Variables can be integer ones ([`LinearProgram::set_integer`]). Such a program is solved by branch
//! and bound over the same solver, and its certificate is a tree ([`LpSolution::tree`]): each branch
//! splits the integers of one variable, and each leaf has multipliers that prove a bound for its part
//! or that nothing is in it.

mod branch;
pub(crate) mod form;
pub(crate) mod lift;
mod lu;
pub(crate) mod num;
mod range;
pub(crate) mod simplex;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

use crate::bigint::BigInt;
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::rational::{Fractions, Rational, Sum};
use form::{Form, Var};
use lift::{Check, Claim, check};
use range::Optimum;
use simplex::{Budget, End, PIVOT_TOL, Simplex, Work, guide, pivot_limit};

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

    /// Whether the multiplier of such a constraint can have this sign in a minimization: not positive
    /// for `<=`, not negative for `>=`.
    fn allows_dual(self, sign: Ordering) -> bool {
        self == Relation::Equal || self.holds(sign)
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

/// The names of the variables or of the constraints of a program. Those without one take no part.
#[derive(Clone, Debug, Default)]
struct Names {
    names: BTreeMap<usize, Arc<str>>,
    positions: HashMap<Arc<str>, usize>,
}

impl Names {
    /// Refuses a name that something has already; `what` says what has names here.
    fn check(&self, what: &str, name: &str) -> Result<()> {
        match self.positions.get(name) {
            None => Ok(()),
            Some(other) => Err(Error::InvalidArgument(format!(
                "the name {name:?} is that of {what} {other} already"
            ))),
        }
    }

    fn insert(&mut self, position: usize, name: &str) {
        let name: Arc<str> = name.into();
        self.names.insert(position, Arc::clone(&name));
        self.positions.insert(name, position);
    }

    fn get(&self, position: usize) -> Option<&str> {
        self.names.get(&position).map(|name| &**name)
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.positions.get(name).copied()
    }
}

/// A linear program over rational numbers: an objective to minimize or maximize, variables
/// with optional lower and upper bounds, and linear constraints. Costs, bounds and right-hand sides
/// can be changed, and [`LinearProgram::solve_from`] solves the changed program from the basis of an
/// earlier solution. A clone shares the coefficients of the constraints and the names with the original.
///
/// Variables and constraints are numbered from 0 in the order in which they are added. They can have
/// names besides ([`LinearProgram::add_named_variable`], [`LinearProgram::add_named_constraint`]), and
/// [`LinearProgram::variable_named`] and [`LinearProgram::constraint_named`] find the numbers.
#[derive(Clone, Debug)]
pub struct LinearProgram {
    goal: Goal,
    costs: Vec<Rational>,
    lower: Vec<Option<Rational>>,
    upper: Vec<Option<Rational>>,
    /// Which variables have to be integers.
    integer: Vec<bool>,
    rows: Vec<Constraint>,
    /// The number of coefficients in all of them.
    nonzeros: usize,
    variable_names: Arc<Names>,
    constraint_names: Arc<Names>,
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
    max_pivots: Option<u32>,
    max_nodes: Option<u32>,
}

impl Default for LpOptions {
    fn default() -> Self {
        LpOptions {
            float_guidance: true,
            max_pivots: None,
            max_nodes: None,
        }
    }
}

impl LpOptions {
    /// The defaults: floating-point guidance on, no budget of pivots or nodes.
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

    /// The most pivots that a solve may take, those in floating point and the exact ones together
    /// (default `None`: no limit). One that needs more ends with [`Error::NoConvergence`]. As long as
    /// it does not, a budget changes nothing about the answer. All nodes of an integer program share
    /// it, and that ends with [`Error::IntegerProgramUnfinished`].
    pub fn with_max_pivots(mut self, max: Option<u32>) -> Self {
        self.max_pivots = max;
        self
    }

    /// The budget of pivots.
    pub fn max_pivots(&self) -> Option<u32> {
        self.max_pivots
    }

    /// The most nodes of an integer program whose relaxation may be solved (default `None`: no limit).
    /// One that needs more ends with [`Error::IntegerProgramUnfinished`]. As long as it does not, the
    /// limit changes nothing about the answer. A program without integer variables has no nodes.
    pub fn with_max_nodes(mut self, max: Option<u32>) -> Self {
        self.max_nodes = max;
        self
    }

    /// The limit of nodes.
    pub fn max_nodes(&self) -> Option<u32> {
        self.max_nodes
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
    /// Refinements of the basis: how often the exact solution at the basis that floating point ended
    /// with refuted it, so that another floating-point solve, with the errors magnified, went on from
    /// there. Its pivots are among `float_pivots`.
    pub refinements: u64,
    /// Runs of the exact simplex: 0 if the exact check proved the basis from floating point, 1 if the
    /// exact simplex had to finish the solve, with or without a pivot.
    pub exact_solves: u64,
    /// Nodes of an integer program whose relaxation was solved, 0 for a program without integer
    /// variables. The other counters are then the sums over all of them.
    pub nodes: u64,
}

impl LpStats {
    fn add(&mut self, more: &LpStats) {
        self.float_pivots += more.float_pivots;
        self.exact_pivots += more.exact_pivots;
        self.bland_pivots += more.bland_pivots;
        self.factorizations += more.factorizations;
        self.basis_repairs += more.basis_repairs;
        self.refinements += more.refinements;
        self.exact_solves += more.exact_solves;
        self.nodes += more.nodes;
    }
}

/// A node of the tree that proves the answer to an integer program ([`LpSolution::tree`]). It stands
/// for a part of the points: at the root for all of them, with the bounds of the integer variables
/// rounded to the integers within.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LpNode {
    /// The points of this part with `x[variable] <= at` are those of the first child, the points with
    /// `x[variable] >= at + 1` those of the second one. The children come later in the list.
    Branch {
        /// The integer variable.
        variable: usize,
        /// The integer that it is split at.
        at: BigInt,
        /// The positions of the two nodes.
        children: [usize; 2],
    },
    /// No point of this part has a better objective than `bound`.
    Bound {
        /// The optimum of the part if no variable had to be an integer.
        bound: Rational,
        /// Its [dual values](LpSolution::duals) by constraint, without those that are zero.
        duals: Vec<(usize, Rational)>,
    },
    /// This part is empty.
    Infeasible {
        /// [Farkas multipliers](LpSolution::duals) by constraint, without those that are zero.
        duals: Vec<(usize, Rational)>,
    },
}

/// How far the search of an integer program came when it reached a limit
/// ([`Error::IntegerProgramUnfinished`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LpUnfinished {
    /// The limit that was reached.
    pub limit: u32,
    /// What it limits: `"nodes"` or `"pivots"`.
    pub what: &'static str,
    /// The best feasible point so far, after its objective.
    pub best: Option<(Rational, Vec<Rational>)>,
    /// No feasible point has a better objective than this one. `None` if the relaxation of the whole
    /// program was not solved yet, or is unbounded.
    pub bound: Option<Rational>,
}

impl fmt::Display for LpUnfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (limit, what) = (self.limit, self.what);
        write!(
            f,
            "the integer program is not solved within {limit} {what}: "
        )?;
        match &self.best {
            Some((objective, _)) => {
                write!(f, "the best answer so far has the objective {objective}")?
            }
            None => write!(f, "there is no answer so far")?,
        }
        match &self.bound {
            Some(bound) => write!(f, ", and none is better than {bound}"),
            None => write!(f, ", and no bound"),
        }
    }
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
    tree: Option<Vec<LpNode>>,
}

/// What an [`LpSolution`] consists of, to save it and to make it again ([`LpSolution::from_parts`]).
/// The fields are what the methods of the solution of the same names return.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct LpParts {
    pub status: LpStatus,
    pub objective: Option<Rational>,
    pub values: Vec<Rational>,
    pub duals: Vec<Rational>,
    pub reduced_costs: Vec<Rational>,
    pub ray: Vec<Rational>,
    pub basis: LpBasis,
    pub stats: LpStats,
    pub tree: Option<Vec<LpNode>>,
}

impl LinearProgram {
    /// An empty program with the given goal.
    pub fn new(goal: Goal) -> Self {
        LinearProgram {
            goal,
            costs: Vec::new(),
            lower: Vec::new(),
            upper: Vec::new(),
            integer: Vec::new(),
            rows: Vec::new(),
            nonzeros: 0,
            variable_names: Arc::default(),
            constraint_names: Arc::default(),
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
        self.integer.push(false);
        Ok(self.costs.len() - 1)
    }

    /// [`LinearProgram::add_variable`] with a name for the variable; [`Error::InvalidArgument`] also if
    /// another variable has it. A constraint can have the same name.
    pub fn add_named_variable(
        &mut self,
        name: &str,
        cost: Rational,
        lower: Option<Rational>,
        upper: Option<Rational>,
    ) -> Result<usize> {
        self.variable_names.check("variable", name)?;
        let j = self.add_variable(cost, lower, upper)?;
        Arc::make_mut(&mut self.variable_names).insert(j, name);
        Ok(j)
    }

    /// Adds the constraint `Σ coefficient · x[variable]  relation  rhs`; returns its index.
    /// Zero coefficients are dropped. [`Error::InvalidArgument`] for an unknown variable or a
    /// variable listed twice. [`Error::LimitExceeded`] if there are already 2³¹ constraints, or if
    /// all of them together would have 2³² nonzero coefficients or more.
    pub fn add_constraint(
        &mut self,
        coefficients: impl IntoIterator<Item = (usize, Rational)>,
        relation: Relation,
        rhs: Rational,
    ) -> Result<usize> {
        let row = self.rows.len();
        check_position(row)?;
        let ticker = Ticker::new();
        let mut coefficients = cancel::collect(coefficients.into_iter().inspect(|_| ticker.tick()));
        for (j, _) in &coefficients {
            ticker.tick();
            if *j >= self.costs.len() {
                return Err(Error::InvalidArgument(format!(
                    "constraint {row}: unknown variable {j} (there are {})",
                    self.costs.len()
                )));
            }
        }
        cancel::stable_sort_by(&mut coefficients, |a, b| a.0.cmp(&b.0));
        if let Some(w) = coefficients.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(Error::InvalidArgument(format!(
                "constraint {row}: variable {} appears more than once",
                w[0].0
            )));
        }
        coefficients.retain(|(_, a)| !a.is_zero());
        self.nonzeros = check_nonzeros(self.nonzeros, coefficients.len())?;
        self.rows.push(Constraint {
            coefficients: coefficients.into(),
            relation,
            rhs,
        });
        Ok(row)
    }

    /// [`LinearProgram::add_constraint`] with a name for the constraint; [`Error::InvalidArgument`] also
    /// if another constraint has it. A variable can have the same name.
    pub fn add_named_constraint(
        &mut self,
        name: &str,
        coefficients: impl IntoIterator<Item = (usize, Rational)>,
        relation: Relation,
        rhs: Rational,
    ) -> Result<usize> {
        self.constraint_names.check("constraint", name)?;
        let i = self.add_constraint(coefficients, relation, rhs)?;
        Arc::make_mut(&mut self.constraint_names).insert(i, name);
        Ok(i)
    }

    /// The name of variable `j`, if it has one.
    pub fn variable_name(&self, j: usize) -> Option<&str> {
        self.variable_names.get(j)
    }

    /// The name of constraint `i`, if it has one.
    pub fn constraint_name(&self, i: usize) -> Option<&str> {
        self.constraint_names.get(i)
    }

    /// The variable with this name.
    pub fn variable_named(&self, name: &str) -> Option<usize> {
        self.variable_names.position(name)
    }

    /// The constraint with this name.
    pub fn constraint_named(&self, name: &str) -> Option<usize> {
        self.constraint_names.position(name)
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

    /// Whether variable `j` has to be an integer. A new variable does not. With one that does, the
    /// program is an integer program: [`LinearProgram::solve`] then searches for the best point among
    /// those with integers there, and [`LpSolution::tree`] proves it.
    ///
    /// ```
    /// use chronograph_core::Rational;
    /// use chronograph_core::lp::{LinearProgram, Relation};
    ///
    /// // maximize 5x + 4y subject to 6x + 5y <= 9, x and y integers >= 0
    /// let r = |v: i64| Rational::from(v);
    /// let mut lp = LinearProgram::maximize();
    /// let x = lp.add_variable(r(5), Some(r(0)), None)?;
    /// let y = lp.add_variable(r(4), Some(r(0)), None)?;
    /// lp.add_constraint([(x, r(6)), (y, r(5))], Relation::LessEqual, r(9))?;
    /// assert_eq!(lp.solve()?.objective(), Some(&Rational::new(15, 2)?)); // x = 3/2
    ///
    /// lp.set_integer(x, true)?;
    /// lp.set_integer(y, true)?;
    /// let s = lp.solve()?;
    /// assert_eq!(s.objective(), Some(&r(5)));
    /// assert_eq!(s.values(), &[r(1), r(0)]);
    /// s.verify(&lp)?; // checks the tree of the search, without the solver
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn set_integer(&mut self, j: usize, integer: bool) -> Result<()> {
        self.check_variable(j)?;
        self.integer[j] = integer;
        Ok(())
    }

    /// Changes the right-hand side of constraint `i`; [`Error::InvalidArgument`] for an unknown
    /// constraint.
    pub fn set_rhs(&mut self, i: usize, rhs: Rational) -> Result<()> {
        self.check_constraint(i)?;
        self.rows[i].rhs = rhs;
        Ok(())
    }

    fn check_constraint(&self, i: usize) -> Result<()> {
        if i < self.rows.len() {
            return Ok(());
        }
        Err(Error::InvalidArgument(format!(
            "unknown constraint {i} (there are {})",
            self.rows.len()
        )))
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

    /// Whether variable `j` has to be an integer (panics if out of range).
    pub fn is_integer(&self, j: usize) -> bool {
        self.integer[j]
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
        let solution = if self.integer.contains(&true) {
            branch::solve(self, start, options)?
        } else {
            let mut budget = Budget::new(options.max_pivots);
            let (outcome, basis, stats) =
                solve_form(self.form(), start, options.float_guidance, &mut budget)?;
            self.translate(outcome, basis, stats)
        };
        solution.verify(self)?;
        Ok(solution)
    }

    /// The computational form (costs negated when maximizing).
    fn form(&self) -> Form<Rational> {
        let rows = self.rows.iter().map(|row| &*row.coefficients);
        let mut form = Form::from_rows(self.costs.len(), rows);
        let ticker = Ticker::new();
        for row in &self.rows {
            ticker.tick();
            let b = Some(row.rhs.clone());
            let (lower, upper) = match row.relation {
                Relation::LessEqual => (None, b),
                Relation::GreaterEqual => (b, None),
                Relation::Equal => (b.clone(), b),
            };
            form.add_row(lower, upper);
        }
        for ((c, lower), upper) in self.costs.iter().zip(&self.lower).zip(&self.upper) {
            ticker.tick();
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
                tree: None,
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
                tree: None,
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
                tree: None,
            },
        }
    }

    /// The value of the objective at `x`.
    fn value_at(&self, x: &Fractions) -> Rational {
        let sum: Sum = self.costs.iter().zip(&x.numerators).collect();
        &sum.total() / &Rational::from(x.denominator.clone())
    }

    /// Whether the values, which `x` has over one denominator, are feasible: how the left-hand sides
    /// compare with the right-hand sides, or what is violated.
    fn check_values(&self, values: &[Rational], x: &Fractions) -> Checked<Vec<Ordering>> {
        let ticker = Ticker::new();
        for (j, v) in values.iter().enumerate() {
            ticker.tick();
            if self.lower[j].as_ref().is_some_and(|l| v < l)
                || self.upper[j].as_ref().is_some_and(|u| v > u)
            {
                return Err(format!("variable {j} = {v} violates its bounds"));
            }
            if self.integer[j] && !v.is_integer() {
                return Err(format!("variable {j} = {v} is not an integer"));
            }
        }
        let unit = Rational::from(x.denominator.clone());
        let mut orders = Vec::with_capacity(self.rows.len());
        for (i, row) in self.rows.iter().enumerate() {
            ticker.tick();
            let a = row.dot(&x.numerators);
            let order = a.cmp(&(&row.rhs * &unit));
            if !row.relation.holds(order) {
                let (a, relation) = (&a / &unit, row.relation.as_str());
                return Err(format!("constraint {i}: {a} {relation} {} fails", row.rhs));
            }
            orders.push(order);
        }
        Ok(orders)
    }

    /// `Aᵀ y` and `b · y`.
    fn combined(&self, y: &[BigInt]) -> (Vec<Sum>, Rational) {
        let mut columns = vec![Sum::new(); self.costs.len()];
        for (row, y) in self.rows.iter().zip(y).filter(|(_, y)| !y.is_zero()) {
            for (j, a) in row.coefficients.iter() {
                columns[*j].add(a, y);
            }
        }
        let right: Sum = self.rows.iter().map(|row| &row.rhs).zip(y).collect();
        (columns, right.total())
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

/// The number of nonzero coefficients once there are `more`: the factorization of a basis counts its
/// entries in 32 bits.
pub(crate) fn check_nonzeros(count: usize, more: usize) -> Result<usize> {
    let sum = count.checked_add(more).filter(|&s| s <= u32::MAX as usize);
    sum.ok_or_else(|| {
        Error::LimitExceeded(
            "a linear program can have at most 2^32 - 1 nonzero coefficients".into(),
        )
    })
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
    float_guidance: bool,
    budget: &mut Budget,
) -> Result<(Outcome, LpBasis, LpStats)> {
    let mut found = if float_guidance {
        guide(&form, start, budget)?
    } else {
        Default::default()
    };
    let proved = match (&mut found.basis, &mut found.claim) {
        (Some(basis), Some(claim)) => prove(&form, basis, claim, &mut found.work, budget)?,
        _ => None,
    };
    let mut stats = LpStats {
        float_pivots: found.work.pivots,
        factorizations: found.work.refactors,
        basis_repairs: found.work.repairs,
        refinements: found.work.refinements,
        ..LpStats::default()
    };
    if let Some(outcome) = proved {
        return Ok((outcome, found.basis.expect("a proved basis"), stats));
    }
    let mut exact = Simplex::new(form, found.basis.as_ref().or(start));
    exact.first = match found.claim {
        Some(Claim::Infeasible { basic: v, .. } | Claim::Unbounded { entering: v, .. }) => Some(v),
        _ => None,
    };
    let outcome = exact_outcome(&mut exact, budget)?;
    stats.exact_solves = 1;
    stats.exact_pivots = exact.work.pivots;
    stats.bland_pivots = exact.work.bland;
    stats.factorizations += exact.work.refactors;
    stats.basis_repairs += exact.work.repairs;
    Ok((outcome, exact.basis(), stats))
}

/// Solves in floating point after the first one, before the exact simplex takes over.
const REFINEMENTS: u32 = 20;

/// Proves what a basis found in floating point shows. Where the exact solution at it refutes that, by
/// something that the tolerances hid, another floating-point solve looks at the program from there,
/// with the errors magnified (Gleixner, Steffy and Wolter 2016), and the basis becomes the one that it
/// ends with. `None` if that leads nowhere, or takes more pivots than a solve of this size may.
pub(crate) fn prove(
    form: &Form<Rational>,
    basis: &mut LpBasis,
    claim: &mut Claim,
    work: &mut Work,
    budget: &mut Budget,
) -> Result<Option<Outcome>> {
    let mut least_pivot = PIVOT_TOL;
    let mut pivots_left = pivot_limit(form.sizes());
    for refinements in 0..=REFINEMENTS {
        work.refactors += 1;
        let mut nearby = match check(form, basis, *claim) {
            Some(Check::Proved(outcome)) => return Ok(Some(outcome)),
            Some(Check::Refuted(form)) if refinements < REFINEMENTS => form,
            _ => return Ok(None),
        };
        nearby.balance(Some(basis));
        let mut s = Simplex::new(nearby, Some(basis));
        s.least_pivot = least_pivot;
        let end = s.solve(budget.limit(Some(pivots_left)));
        budget.spend(s.work.pivots)?;
        pivots_left -= s.work.pivots;
        work.add(&s.work);
        work.refinements += 1;
        if end == End::Overflow {
            return Ok(None);
        }
        let next = s.basis();
        if next == *basis {
            // The way out may be a pivot that looked too small to be one.
            if least_pivot < PIVOT_TOL {
                return Ok(None);
            }
            least_pivot = 1e-14;
        }
        *basis = next;
        match s.claim(end) {
            Some(next) => *claim = next,
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// Solves from the current basis of the simplex and reads the certificate off the last one.
pub(crate) fn exact_outcome(exact: &mut Simplex<Rational>, budget: &mut Budget) -> Result<Outcome> {
    let n = exact.form.sizes()[0];
    let end = exact.solve(budget.limit(None));
    budget.spend(exact.work.pivots)?;
    Ok(match end {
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
    })
}

/// What a part of a certificate shows, or the first condition that it violates.
type Checked<T> = std::result::Result<T, String>;

/// The multipliers combine the constraints to one that no point within these bounds satisfies.
fn check_farkas(
    lp: &LinearProgram,
    duals: &[Rational],
    lower: &[Option<Rational>],
    upper: &[Option<Rational>],
) -> Checked<()> {
    let ticker = Ticker::new();
    for (i, y) in duals.iter().enumerate() {
        ticker.tick();
        if !lp.rows[i].relation.allows_dual(y.signum()) {
            return Err(format!("Farkas multiplier {i} has the wrong sign"));
        }
    }
    let y = Fractions::new(duals.iter());
    let (g, rhs) = lp.combined(&y.numerators);
    let mut best = Rational::zero();
    for (j, g) in g.into_iter().map(Sum::total).enumerate() {
        ticker.tick();
        let bound = match g.signum() {
            Ordering::Greater => &upper[j],
            Ordering::Less => &lower[j],
            Ordering::Equal => continue,
        };
        let Some(bound) = bound else {
            return Err(format!("variable {j} is unbounded in the Farkas direction"));
        };
        best = &best + &(&g * bound);
    }
    if best >= rhs {
        let unit = Rational::from(y.denominator);
        let (best, rhs) = (&best / &unit, &rhs / &unit);
        return Err(format!(
            "the combination reaches {best} within the bounds, not below {rhs}"
        ));
    }
    Ok(())
}

/// The best objective that the duals leave possible within these bounds: every feasible point there
/// has this one or a worse one.
fn reaches(
    lp: &LinearProgram,
    duals: &[Rational],
    lower: &[Option<Rational>],
    upper: &[Option<Rational>],
) -> Checked<Rational> {
    // The signs in a minimization.
    let sense = |sign: Ordering| match lp.goal {
        Goal::Minimize => sign,
        Goal::Maximize => sign.reverse(),
    };
    let ticker = Ticker::new();
    for (i, y) in duals.iter().enumerate() {
        ticker.tick();
        if !lp.rows[i].relation.allows_dual(sense(y.signum())) {
            return Err(format!("dual {i} has the wrong sign"));
        }
    }
    let y = Fractions::new(duals.iter());
    let unit = Rational::from(y.denominator.clone());
    let (g, mut best) = lp.combined(&y.numerators);
    for (j, g) in g.into_iter().enumerate() {
        ticker.tick();
        let d = &(&lp.costs[j] * &unit) - &g.total();
        let bound = match sense(d.signum()) {
            Ordering::Greater => &lower[j],
            Ordering::Less => &upper[j],
            Ordering::Equal => continue,
        };
        let Some(bound) = bound else {
            return Err(format!(
                "variable {j} is unbounded in the direction of its reduced cost"
            ));
        };
        best = &best + &(&d * bound);
    }
    Ok(&best / &unit)
}

impl LpSolution {
    /// The solution with these parts, as [`LpSolution::into_parts`] returned them.
    /// [`Error::InvalidArgument`] if there are some that a solution of this status does not have.
    /// Nothing else is checked: whether it solves a program is what [`LpSolution::verify`] finds out.
    pub fn from_parts(parts: LpParts) -> Result<Self> {
        let LpParts {
            status,
            objective,
            values,
            duals,
            reduced_costs,
            ray,
            basis,
            stats,
            tree,
        } = parts;
        let unexpected = match status {
            LpStatus::Optimal => objective.is_none() || !ray.is_empty(),
            LpStatus::Infeasible => {
                objective.is_some()
                    || !(values.is_empty() && reduced_costs.is_empty() && ray.is_empty())
            }
            LpStatus::Unbounded => {
                objective.is_some()
                    || !(duals.is_empty() && reduced_costs.is_empty())
                    || tree.is_some()
            }
        };
        // The prices of a tree are those of its leaves.
        let twice = tree.is_some() && !(duals.is_empty() && reduced_costs.is_empty());
        if unexpected || twice {
            return Err(Error::InvalidArgument(format!(
                "these are not the parts of an {status} solution"
            )));
        }
        Ok(LpSolution {
            status,
            objective,
            values,
            duals,
            reduced_costs,
            ray,
            basis,
            stats,
            tree,
        })
    }

    /// Takes the solution apart, for example to save it.
    pub fn into_parts(self) -> LpParts {
        LpParts {
            status: self.status,
            objective: self.objective,
            values: self.values,
            duals: self.duals,
            reduced_costs: self.reduced_costs,
            ray: self.ray,
            basis: self.basis,
            stats: self.stats,
            tree: self.tree,
        }
    }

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
    /// unbounded, and for an integer program, where each leaf of the [tree](LpSolution::tree) has its own.
    pub fn duals(&self) -> &[Rational] {
        &self.duals
    }

    /// Per variable, for an optimal program: `cost - Aᵀ duals`, the rate at which the optimal
    /// objective changes with the variable's active bound (0 for variables strictly between
    /// their bounds); empty otherwise, and for an integer program.
    pub fn reduced_costs(&self) -> &[Rational] {
        &self.reduced_costs
    }

    /// For an unbounded program, a direction `r` such that `values + t · r` is feasible for
    /// every `t >= 0` and improves the objective with `t`; empty otherwise. In an integer program it
    /// has integers for the integer variables, so every integer `t` gives a feasible point.
    pub fn ray(&self) -> &[Rational] {
        &self.ray
    }

    /// The basis that the solve ended with, whatever the status: the start for
    /// [`LinearProgram::solve_from`] when the program has changed. For an integer program it is the
    /// one of its relaxation, the program without the integers.
    pub fn basis(&self) -> &LpBasis {
        &self.basis
    }

    /// The tree that proves the answer to an integer program, its root first: the leaves hold every
    /// feasible point, and each has a bound that is not better than the [objective](LpSolution::objective),
    /// or proves that it is empty. `None` for a program without integer variables, and for an unbounded
    /// one, which the values and the [ray](LpSolution::ray) prove.
    ///
    /// Nodes that the search split although their own bound is not better than the optimum are leaves
    /// here. So it has at most as many nodes as [`LpStats::nodes`], or the root alone.
    pub fn tree(&self) -> Option<&[LpNode]> {
        self.tree.as_deref()
    }

    /// Work counters of the solve.
    pub fn stats(&self) -> LpStats {
        self.stats
    }

    /// The lowest and the highest right-hand side of constraint `i` for which the basis of this
    /// solution stays optimal, everything else in `lp` as it is; `None` where there is no end. Between
    /// them the optimal objective moves by the [dual](LpSolution::duals) times the change.
    ///
    /// The range belongs to the basis. Where several bases are optimal, another one can have another
    /// range, and that of a degenerate one can end at the present right-hand side, in one direction or
    /// in both, although the optimum goes on in the same way. Each call factorizes the basis again.
    ///
    /// `lp` is the program that this is the solution of. It may have changed since, as long as the
    /// basis is still optimal: [`Error::InvalidArgument`] if it is not, if the solution is none of an
    /// optimal program, and for an unknown constraint.
    ///
    /// ```
    /// use chronograph_core::Rational;
    /// use chronograph_core::lp::{LinearProgram, Relation};
    ///
    /// // maximize 3x + 2y subject to x + y <= 4, x + 3y <= 9, 0 <= x <= 3, y >= 0
    /// let r = |v: i64| Rational::from(v);
    /// let mut lp = LinearProgram::maximize();
    /// let x = lp.add_variable(r(3), Some(r(0)), Some(r(3)))?;
    /// let y = lp.add_variable(r(2), Some(r(0)), None)?;
    /// lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(4))?;
    /// lp.add_constraint([(x, r(1)), (y, r(3))], Relation::LessEqual, r(9))?;
    /// let s = lp.solve()?;
    /// assert_eq!(s.rhs_range(&lp, 0)?, (Some(r(3)), Some(r(5)))); // the price 2 holds from 3 to 5
    /// assert_eq!(s.rhs_range(&lp, 1)?, (Some(r(6)), None));
    /// assert_eq!(s.cost_range(&lp, y)?, (Some(r(0)), Some(r(3))));
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn rhs_range(
        &self,
        lp: &LinearProgram,
        i: usize,
    ) -> Result<(Option<Rational>, Option<Rational>)> {
        lp.check_constraint(i)?;
        self.at_optimum(lp, |optimum| optimum.rhs(i))
    }

    /// The lowest and the highest cost of variable `j` for which the basis of this solution stays
    /// optimal, and with it the [values](LpSolution::values). Otherwise like [`LpSolution::rhs_range`].
    pub fn cost_range(
        &self,
        lp: &LinearProgram,
        j: usize,
    ) -> Result<(Option<Rational>, Option<Rational>)> {
        lp.check_variable(j)?;
        let (lower, upper) = self.at_optimum(lp, |optimum| optimum.cost(j))?;
        Ok(match lp.goal {
            Goal::Minimize => (lower, upper),
            Goal::Maximize => (upper.map(|c| -c), lower.map(|c| -c)),
        })
    }

    fn at_optimum<T>(&self, lp: &LinearProgram, f: impl FnOnce(Optimum<'_>) -> T) -> Result<T> {
        if self.status != LpStatus::Optimal {
            return Err(Error::InvalidArgument(format!(
                "only an optimal solution has ranges, not an {} one",
                self.status
            )));
        }
        if self.tree.is_some() || lp.integer.contains(&true) {
            return Err(Error::InvalidArgument(
                "an integer program has no ranges: its optimum belongs to no basis".into(),
            ));
        }
        let form = lp.form();
        let optimum = Optimum::new(&form, &self.basis).ok_or_else(|| {
            Error::InvalidArgument(
                "the basis of the solution is not optimal for this program: solve it again".into(),
            )
        })?;
        Ok(f(optimum))
    }

    /// Checks the certificate against `lp` in exact arithmetic: `Ok(())` if it proves the
    /// status, [`Error::InvalidArgument`] naming the first failed condition otherwise.
    /// [`LinearProgram::solve`] calls it before returning.
    ///
    /// The solution may come [from its parts](LpSolution::from_parts), and `lp` may have changed since
    /// it was solved: `Ok` then says that the answer still holds. A rejection says only that this
    /// certificate does not prove it; the same values can be optimal with another one.
    pub fn verify(&self, lp: &LinearProgram) -> Result<()> {
        // Vectors are taken over one denominator, and conditions times that, so that the sums are sums
        // of integers.
        let checked = match (self.status, &self.tree) {
            (LpStatus::Optimal, None) => self.check_optimal(lp),
            (LpStatus::Infeasible, None) => self.check_infeasible(lp),
            (LpStatus::Unbounded, _) => self.check_unbounded(lp),
            (LpStatus::Optimal, Some(tree)) => self.check_integer_optimal(lp, tree),
            (LpStatus::Infeasible, Some(tree)) => branch::check_tree(lp, tree, None),
        };
        checked.map_err(|what| {
            Error::InvalidArgument(format!("linear program certificate rejected: {what}"))
        })
    }

    /// The values are feasible, the duals too, and both have the same objective value.
    fn check_optimal(&self, lp: &LinearProgram) -> Checked<()> {
        let (n, m) = (lp.costs.len(), lp.rows.len());
        if self.values.len() != n || self.duals.len() != m || self.reduced_costs.len() != n {
            return Err("wrong number of values".into());
        }
        let x = Fractions::new(self.values.iter());
        let orders = lp.check_values(&self.values, &x)?;
        // The signs in a minimization: those of a maximization are the opposite ones.
        let sense = |sign: Ordering| match lp.goal {
            Goal::Minimize => sign,
            Goal::Maximize => sign.reverse(),
        };
        let ticker = Ticker::new();
        for (i, y) in self.duals.iter().enumerate() {
            ticker.tick();
            if !lp.rows[i].relation.allows_dual(sense(y.signum())) {
                return Err(format!("dual {i} has the wrong sign"));
            }
            if !y.is_zero() && orders[i] != Ordering::Equal {
                return Err(format!(
                    "complementary slackness: constraint {i} has a nonzero dual but is not tight"
                ));
            }
        }
        let both = Fractions::new(self.duals.iter().chain(&self.reduced_costs));
        let unit = Rational::from(both.denominator);
        let (y, d) = both.numerators.split_at(m);
        let (g, from_rows) = lp.combined(y);
        let mut from_bounds = Sum::new();
        for (j, (d, g)) in d.iter().zip(g).enumerate() {
            ticker.tick();
            let expected = &(&lp.costs[j] * &unit) - &g.total();
            if !expected.is_integer() || expected.numer() != d {
                return Err(format!("reduced cost {j} does not match the duals"));
            }
            let sign = d.signum();
            let (bound, side) = match sense(sign) {
                Ordering::Greater => (&lp.lower[j], "lower"),
                Ordering::Less => (&lp.upper[j], "upper"),
                Ordering::Equal => continue,
            };
            match bound {
                Some(b) if self.values[j] == *b => from_bounds.add(b, d),
                _ => {
                    let sign = if sign == Ordering::Greater {
                        "positive"
                    } else {
                        "negative"
                    };
                    return Err(format!(
                        "variable {j}: {sign} reduced cost but not at its {side} bound"
                    ));
                }
            }
        }
        let objective = lp.value_at(&x);
        if self.objective.as_ref() != Some(&objective) {
            return Err("the objective value does not match the values".into());
        }
        if &objective * &unit != &from_rows + &from_bounds.total() {
            return Err(format!(
                "primal objective {objective} differs from the dual objective"
            ));
        }
        Ok(())
    }

    /// The values are feasible integers, and no leaf of the tree has better ones.
    fn check_integer_optimal(&self, lp: &LinearProgram, tree: &[LpNode]) -> Checked<()> {
        if self.values.len() != lp.costs.len() {
            return Err("wrong number of values".into());
        }
        let x = Fractions::new(self.values.iter());
        lp.check_values(&self.values, &x)?;
        let objective = lp.value_at(&x);
        if self.objective.as_ref() != Some(&objective) {
            return Err("the objective value does not match the values".into());
        }
        branch::check_tree(lp, tree, Some(&objective))
    }

    /// The Farkas multipliers combine the constraints to one that no point within the bounds satisfies.
    fn check_infeasible(&self, lp: &LinearProgram) -> Checked<()> {
        if self.duals.len() != lp.rows.len() {
            return Err("wrong number of Farkas multipliers".into());
        }
        check_farkas(lp, &self.duals, &lp.lower, &lp.upper)
    }

    /// The values are feasible, and the ray improves the objective without an end.
    fn check_unbounded(&self, lp: &LinearProgram) -> Checked<()> {
        let n = lp.costs.len();
        if self.values.len() != n || self.ray.len() != n {
            return Err("wrong number of values".into());
        }
        lp.check_values(&self.values, &Fractions::new(self.values.iter()))?;
        let ticker = Ticker::new();
        for (j, r) in self.ray.iter().enumerate() {
            ticker.tick();
            if lp.integer[j] && !r.is_integer() {
                return Err(format!(
                    "the ray step for variable {j} = {r} is not an integer"
                ));
            }
            if (r.is_positive() && lp.upper[j].is_some())
                || (r.is_negative() && lp.lower[j].is_some())
            {
                return Err(format!("the ray leaves the bounds of variable {j}"));
            }
        }
        let ray = Fractions::new(self.ray.iter());
        for (i, row) in lp.rows.iter().enumerate() {
            ticker.tick();
            if !row.relation.holds(row.dot(&ray.numerators).signum()) {
                return Err(format!("the ray leaves constraint {i}"));
            }
        }
        let improving = match lp.goal {
            Goal::Minimize => Ordering::Less,
            Goal::Maximize => Ordering::Greater,
        };
        if lp.value_at(&ray).signum() != improving {
            return Err("the ray does not improve the objective".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_and_nonzeros_end_at_their_limits() {
        let all = u32::MAX as usize;
        assert!(check_position(Var::LOGICAL as usize - 1).is_ok());
        assert_eq!(check_nonzeros(all - 5, 5), Ok(all));
        for (count, more) in [(all - 5, 6), (all, 1), (1, usize::MAX)] {
            assert!(matches!(
                check_nonzeros(count, more),
                Err(Error::LimitExceeded(_))
            ));
        }
        assert!(matches!(
            check_position(Var::LOGICAL as usize),
            Err(Error::LimitExceeded(_))
        ));
        // A constraint that is one too many leaves the program as it was.
        let mut lp = LinearProgram::minimize();
        let x = lp.add_variable(Rational::one(), None, None).unwrap();
        lp.nonzeros = all - 1;
        let mut add = |a: i64| {
            let row = [(x, Rational::from(a))];
            lp.add_constraint(row, Relation::Equal, Rational::one())
        };
        assert_eq!(add(1), Ok(0));
        assert!(matches!(add(1), Err(Error::LimitExceeded(_))));
        assert_eq!(add(0), Ok(1)); // It has no coefficient.
    }
}
