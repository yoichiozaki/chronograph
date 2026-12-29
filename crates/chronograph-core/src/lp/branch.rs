//! Integer programs: branch and bound over the exact solver, and the check of its tree.
//!
//! Every node is the program with narrower bounds of its integer variables. The next one is that with
//! the best bound, of equal ones the newest, and it is split at the variable whose value is farthest
//! from an integer, of equal ones the first. Nothing here depends on time or on threads.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::form::{Form, Var};
use super::simplex::Budget;
use super::{
    Checked, Goal, LinearProgram, LpBasis, LpNode, LpOptions, LpSolution, LpStats, LpStatus,
    LpUnfinished, Outcome, check_farkas, reaches, solve_form,
};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::rational::{Fractions, Rational, Sum};

/// The largest integer that is not above `x`.
fn floor(x: &Rational) -> Rational {
    let (quotient, rest) = x.numer().div_rem(x.denom()).expect("a denominator");
    let whole = Rational::from_integer(quotient);
    if rest.is_negative() {
        &whole - &Rational::from(1)
    } else {
        whole
    }
}

/// The smallest integer that is not below `x`.
fn ceil(x: &Rational) -> Rational {
    -floor(&-x)
}

/// The bounds of the variables, those of integer ones rounded inwards.
fn integer_bounds(lp: &LinearProgram) -> [Vec<Option<Rational>>; 2] {
    let rounded = |bounds: &[Option<Rational>], round: fn(&Rational) -> Rational| {
        let bounds = bounds.iter().zip(&lp.integer);
        bounds
            .map(|(bound, integer)| match bound {
                Some(b) if *integer => Some(round(b)),
                other => other.clone(),
            })
            .collect()
    };
    [rounded(&lp.lower, ceil), rounded(&lp.upper, floor)]
}

fn is_empty(lower: &Option<Rational>, upper: &Option<Rational>) -> bool {
    matches!((lower, upper), (Some(l), Some(u)) if l > u)
}

fn sparse(numbers: Vec<Rational>) -> Vec<(usize, Rational)> {
    let numbers = numbers.into_iter().enumerate();
    numbers.filter(|(_, y)| !y.is_zero()).collect()
}

/// The better direction to round a variable of an integer program in: the one in which fewer
/// constraints stop it, or the nearest integer if there are as many.
#[derive(Clone, Copy, Debug)]
enum Rounding {
    Down,
    Up,
    Nearest,
}

/// How each variable is rounded in the search for a feasible point.
fn roundings(form: &Form<Rational>) -> Vec<Rounding> {
    let [n, _] = form.sizes();
    let ticker = Ticker::new();
    (0..n)
        .map(|j| {
            let (mut down, mut up) = (0, 0);
            let (rows, values) = form.column(j);
            for (&i, a) in rows.iter().zip(values) {
                ticker.tick();
                let row = Var::logical(i as usize);
                let (below, above) = (form.lower[row].is_some(), form.upper[row].is_some());
                let (falls, rises) = if a.is_positive() {
                    (below, above)
                } else {
                    (above, below)
                };
                down += usize::from(falls);
                up += usize::from(rises);
            }
            match down.cmp(&up) {
                std::cmp::Ordering::Less => Rounding::Down,
                std::cmp::Ordering::Greater => Rounding::Up,
                std::cmp::Ordering::Equal => Rounding::Nearest,
            }
        })
        .collect()
}

/// A branch on `x[variable] <= at` (side 0) or `x[variable] >= at + 1` (side 1).
#[derive(Clone, Debug)]
struct Split {
    variable: usize,
    at: Rational,
}

#[derive(Debug)]
struct Node {
    /// The node that this is a part of, and on which side.
    parent: Option<(usize, usize)>,
    /// The best objective of its relaxation, as a minimization; `None` if that is infeasible.
    bound: Option<Rational>,
    /// The multipliers that prove it.
    duals: Vec<(usize, Rational)>,
    /// Where to split it: `None` if its relaxation is infeasible or has an integer solution.
    split: Option<Split>,
    /// The basis that its parts start from, until it is split.
    basis: Option<LpBasis>,
    /// The parts, once both are solved.
    parts: Option<[usize; 2]>,
}

struct Search<'a> {
    lp: &'a LinearProgram,
    options: LpOptions,
    /// The program as a minimization, with rounded bounds.
    form: Form<Rational>,
    roundings: Vec<Rounding>,
    budget: Budget,
    stats: LpStats,
    nodes: Vec<Node>,
    /// The nodes that can be split. The first has the lowest bound, then the highest number.
    open: BinaryHeap<(Reverse<Rational>, usize)>,
    /// The best integer point so far and its objective, as a minimization.
    best: Option<(Rational, Vec<Rational>)>,
    /// Whether the search is only for a feasible point: the objective is zero.
    any: bool,
}

/// Solves an integer program.
pub(super) fn solve(
    lp: &LinearProgram,
    start: Option<&LpBasis>,
    options: LpOptions,
) -> Result<LpSolution> {
    let mut form = lp.form();
    let [n, m] = form.sizes();
    let [lower, upper] = integer_bounds(lp);
    let empty = lower.iter().zip(&upper).any(|(l, u)| is_empty(l, u));
    form.lower.0[0] = lower;
    form.upper.0[0] = upper;
    let mut solution = LpSolution {
        status: LpStatus::Infeasible,
        objective: None,
        values: Vec::new(),
        duals: Vec::new(),
        reduced_costs: Vec::new(),
        ray: Vec::new(),
        basis: LpBasis::new(
            vec![super::BasisState::Lower; n],
            vec![super::BasisState::Basic; m],
        ),
        stats: LpStats::default(),
        tree: Some(vec![LpNode::Infeasible { duals: Vec::new() }]),
    };
    if empty {
        return Ok(solution);
    }
    let mut search = Search {
        lp,
        options,
        roundings: roundings(&form),
        form,
        budget: Budget::new(options.max_pivots),
        stats: LpStats::default(),
        nodes: Vec::new(),
        open: BinaryHeap::new(),
        best: None,
        any: false,
    };
    let (mut outcome, mut basis) = search.relax(search.form.clone(), start, None)?;
    solution.basis = basis.clone();
    let mut ray = None;
    if let Outcome::Unbounded { ray: way, .. } = outcome {
        // Every multiple of the ray that is an integer one leads from an integer point to better ones.
        // So all that is left to find is such a point.
        ray = Some(way);
        search.any = true;
        search.form.cost.fill(Rational::zero());
        (outcome, basis) = search.relax(search.form.clone(), Some(&basis), None)?;
    }
    search.run(outcome, basis)?;
    solution.stats = search.stats;
    let best = search.best.take();
    match (best, ray) {
        (Some((_, x)), Some(ray)) => {
            solution.status = LpStatus::Unbounded;
            solution.values = x;
            solution.ray = whole_steps(lp, ray);
            solution.tree = None;
        }
        (Some((best, x)), None) => {
            solution.status = LpStatus::Optimal;
            solution.objective = Some(lp.value_at(&Fractions::new(x.iter())));
            solution.values = x;
            solution.tree = Some(search.tree(Some(&best)));
        }
        (None, _) => solution.tree = Some(search.tree(None)),
    }
    Ok(solution)
}

/// The multiple of `ray` that is an integer one for the integer variables.
fn whole_steps(lp: &LinearProgram, ray: Vec<Rational>) -> Vec<Rational> {
    let integers = ray.iter().zip(&lp.integer).filter(|(_, integer)| **integer);
    let steps = Rational::from(Fractions::new(integers.map(|(r, _)| r)).denominator);
    ray.iter().map(|r| r * &steps).collect()
}

impl Search<'_> {
    /// Solves the relaxation of a node. `bound` is what is proved so far.
    fn relax(
        &mut self,
        form: Form<Rational>,
        start: Option<&LpBasis>,
        bound: Option<&Rational>,
    ) -> Result<(Outcome, LpBasis)> {
        if let Some(max) = self.options.max_nodes
            && self.stats.nodes >= u64::from(max)
        {
            return Err(self.unfinished(max, "nodes", bound));
        }
        self.stats.nodes += 1;
        let (outcome, basis, stats) =
            solve_form(form, start, self.options.float_guidance, &mut self.budget).map_err(
                |e| match e {
                    Error::NoConvergence(max) => self.unfinished(max, "pivots", bound),
                    other => other,
                },
            )?;
        self.stats.add(&stats);
        Ok((outcome, basis))
    }

    fn unfinished(&self, limit: u32, what: &'static str, bound: Option<&Rational>) -> Error {
        let sign = |x: &Rational| match self.lp.goal {
            Goal::Minimize => x.clone(),
            Goal::Maximize => -x,
        };
        Error::IntegerProgramUnfinished(Box::new(LpUnfinished {
            limit,
            what,
            best: self.best.as_ref().map(|(z, x)| (sign(z), x.clone())),
            bound: bound.filter(|_| !self.any).map(sign),
        }))
    }

    /// Whether no point of a node with this bound is better than the best one.
    fn is_done(&self, bound: &Rational) -> bool {
        self.best.as_ref().is_some_and(|(best, _)| bound >= best)
    }

    fn run(&mut self, outcome: Outcome, basis: LpBasis) -> Result<()> {
        self.add(None, outcome, basis);
        while let Some((Reverse(bound), id)) = self.open.pop() {
            if self.is_done(&bound) {
                break;
            }
            let basis = self.nodes[id].basis.take().expect("an open node");
            let split = self.nodes[id].split.clone().expect("an open node");
            let form = self.form_of(id);
            let mut parts = [0; 2];
            for (side, part) in parts.iter_mut().enumerate() {
                // The first part can have shown that this node has nothing better.
                if self.is_done(&bound) {
                    return Ok(());
                }
                let mut form = form.clone();
                narrow(&mut form, &split, side);
                let (outcome, basis) = self.relax(form, Some(&basis), Some(&bound))?;
                *part = self.add(Some((id, side)), outcome, basis);
            }
            self.nodes[id].parts = Some(parts);
        }
        Ok(())
    }

    /// The program of a node: the bounds of every split on the way to it, the last ones the narrowest.
    fn form_of(&self, id: usize) -> Form<Rational> {
        let mut way = Vec::new();
        let mut parent = self.nodes[id].parent;
        while let Some((above, side)) = parent {
            way.push((above, side));
            parent = self.nodes[above].parent;
        }
        let mut form = self.form.clone();
        for (above, side) in way.into_iter().rev() {
            let split = self.nodes[above].split.as_ref().expect("a split node");
            narrow(&mut form, split, side);
        }
        form
    }

    fn add(&mut self, parent: Option<(usize, usize)>, outcome: Outcome, basis: LpBasis) -> usize {
        let id = self.nodes.len();
        let mut node = Node {
            parent,
            bound: None,
            duals: Vec::new(),
            split: None,
            basis: None,
            parts: None,
        };
        match outcome {
            Outcome::Infeasible { y } => node.duals = sparse(y),
            Outcome::Optimal { x, y, .. } => {
                node.duals = sparse(match self.lp.goal {
                    Goal::Minimize => y,
                    Goal::Maximize => y.into_iter().map(|y| -y).collect(),
                });
                let bound = self.value(&x);
                node.split = self.split(&x);
                if node.split.is_none() {
                    self.offer(bound.clone(), x);
                } else {
                    self.round(x);
                    if !self.is_done(&bound) {
                        node.basis = Some(basis);
                        self.open.push((Reverse(bound.clone()), id));
                    }
                }
                node.bound = Some(bound);
            }
            Outcome::Unbounded { .. } => unreachable!("a part of a program with an optimum"),
        }
        self.nodes.push(node);
        id
    }

    /// The objective at `x`, as a minimization.
    fn value(&self, x: &[Rational]) -> Rational {
        let x = Fractions::new(x.iter());
        let sum: Sum = self.form.cost.0[0].iter().zip(&x.numerators).collect();
        &sum.total() / &Rational::from(x.denominator)
    }

    /// The split at the value that is farthest from an integer.
    fn split(&self, x: &[Rational]) -> Option<Split> {
        let mut farthest: Option<(Rational, Split)> = None;
        for (variable, x) in x.iter().enumerate() {
            if !self.lp.integer[variable] || x.is_integer() {
                continue;
            }
            let at = floor(x);
            let above = x - &at;
            let below = &Rational::from(1) - &above;
            let distance = above.min(below);
            if farthest.as_ref().is_none_or(|(most, _)| distance > *most) {
                farthest = Some((distance, Split { variable, at }));
            }
        }
        farthest.map(|(_, split)| split)
    }

    /// Keeps an integer point if it is better than the best so far.
    fn offer(&mut self, value: Rational, x: Vec<Rational>) {
        if !self.is_done(&value) {
            self.best = Some((value, x));
        }
    }

    /// Tries the integer point next to the solution of a relaxation.
    fn round(&mut self, mut x: Vec<Rational>) {
        for (j, x) in x.iter_mut().enumerate() {
            if self.lp.integer[j] && !x.is_integer() {
                *x = match self.roundings[j] {
                    Rounding::Down => floor(x),
                    Rounding::Up => ceil(x),
                    Rounding::Nearest => floor(&(&*x + &Rational::new(1, 2).expect("a half"))),
                };
            }
        }
        let value = self.value(&x);
        if !self.is_done(&value) && self.lp.check_values(&x, &Fractions::new(x.iter())).is_ok() {
            self.best = Some((value, x));
        }
    }

    /// The tree without the nodes that its proof does not need: those below one whose own bound is
    /// not better than the optimum.
    fn tree(mut self, best: Option<&Rational>) -> Vec<LpNode> {
        let ticker = Ticker::new();
        let mut tree: Vec<LpNode> = Vec::new();
        let mut stack = vec![(0, None)];
        while let Some((id, parent)) = stack.pop() {
            ticker.tick();
            let number = tree.len();
            if let Some((above, side)) = parent
                && let LpNode::Branch { children, .. } = &mut tree[above]
            {
                let children: &mut [usize; 2] = children;
                children[side] = number;
            }
            let node = &mut self.nodes[id];
            let duals = std::mem::take(&mut node.duals);
            tree.push(match (node.bound.take(), node.parts, node.split.take()) {
                (None, _, _) => LpNode::Infeasible { duals },
                (Some(bound), Some(parts), Some(split)) if best.is_none_or(|b| bound < *b) => {
                    stack.push((parts[1], Some((number, 1))));
                    stack.push((parts[0], Some((number, 0))));
                    LpNode::Branch {
                        variable: split.variable,
                        at: split.at.numer().clone(),
                        children: [0; 2],
                    }
                }
                (Some(bound), _, _) => LpNode::Bound {
                    bound: match self.lp.goal {
                        Goal::Minimize => bound,
                        Goal::Maximize => -bound,
                    },
                    duals,
                },
            });
        }
        tree
    }
}

fn narrow(form: &mut Form<Rational>, split: &Split, side: usize) {
    let v = Var::structural(split.variable);
    if side == 0 {
        form.upper[v] = Some(split.at.clone());
    } else {
        form.lower[v] = Some(&split.at + &Rational::from(1));
    }
}

/// The steps of the walk through a tree.
enum Step {
    Enter(usize),
    /// Sets the lower (0) or upper (1) bound of a variable.
    Set(usize, usize, Option<Rational>),
}

/// The leaves of the tree hold every point of `lp`, and none of them one that is better than
/// `objective`, or any if that is `None`.
pub(super) fn check_tree(
    lp: &LinearProgram,
    tree: &[LpNode],
    objective: Option<&Rational>,
) -> Checked<()> {
    let mut bounds = integer_bounds(lp);
    let mut seen = vec![false; tree.len()];
    let mut steps = vec![Step::Enter(0)];
    while let Some(step) = steps.pop() {
        let id = match step {
            Step::Set(side, j, bound) => {
                bounds[side][j] = bound;
                continue;
            }
            Step::Enter(id) => id,
        };
        let node = tree
            .get(id)
            .ok_or_else(|| format!("there is no node {id}"))?;
        if std::mem::replace(&mut seen[id], true) {
            return Err(format!("node {id} is part of two nodes"));
        }
        match node {
            LpNode::Branch {
                variable: j,
                at,
                children,
            } => {
                let j = *j;
                if lp.integer.get(j) != Some(&true) {
                    return Err(format!("node {id}: variable {j} is no integer variable"));
                }
                let at = Rational::from(at.clone());
                let next = &at + &Rational::from(1);
                let (lower, upper) = (bounds[0][j].clone(), bounds[1][j].clone());
                let below = upper.iter().cloned().fold(at, Ord::min);
                let above = lower.iter().cloned().fold(next, Ord::max);
                // The last one is the first to be done.
                steps.extend([
                    Step::Set(0, j, lower),
                    Step::Enter(children[1]),
                    Step::Set(0, j, Some(above)),
                    Step::Set(1, j, upper),
                    Step::Enter(children[0]),
                    Step::Set(1, j, Some(below)),
                ]);
            }
            LpNode::Bound { bound, duals } => {
                check_leaf(lp, &bounds, duals, Some(bound))
                    .map_err(|what| format!("node {id}: {what}"))?;
                let better = match (objective, lp.goal) {
                    (None, _) => return Err(format!("node {id} is not shown to be infeasible")),
                    (Some(best), Goal::Minimize) => bound < best,
                    (Some(best), Goal::Maximize) => bound > best,
                };
                if better {
                    return Err(format!(
                        "node {id}: its bound {bound} is better than the answer"
                    ));
                }
            }
            LpNode::Infeasible { duals } => {
                check_leaf(lp, &bounds, duals, None)
                    .map_err(|what| format!("node {id}: {what}"))?;
            }
        }
    }
    match seen.iter().position(|seen| !seen) {
        Some(id) => Err(format!("node {id} is part of no node")),
        None => Ok(()),
    }
}

/// The multipliers of a leaf prove its bound, or without one that it is infeasible.
fn check_leaf(
    lp: &LinearProgram,
    [lower, upper]: &[Vec<Option<Rational>>; 2],
    duals: &[(usize, Rational)],
    bound: Option<&Rational>,
) -> Checked<()> {
    let mut y = vec![Rational::zero(); lp.rows.len()];
    let mut last = None;
    for (i, value) in duals {
        if *i >= y.len() || last.is_some_and(|last| last >= *i) {
            return Err("its multipliers are not in the order of the constraints".into());
        }
        last = Some(*i);
        y[*i] = value.clone();
    }
    match bound {
        // Bounds that leave nothing need no other proof.
        None if lower.iter().zip(upper).any(|(l, u)| is_empty(l, u)) => Ok(()),
        None => check_farkas(lp, &y, lower, upper),
        Some(bound) => {
            let proved = reaches(lp, &y, lower, upper)?;
            if proved != *bound {
                return Err(format!("its multipliers prove {proved}, not {bound}"));
            }
            Ok(())
        }
    }
}
