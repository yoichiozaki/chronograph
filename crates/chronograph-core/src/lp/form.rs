//! Linear programs in the computational form of the simplex methods.
//!
//! Structural columns `x_0 … x_{n-1}` and one logical variable per row, `s_i = a_i · x`, so that
//! `A x - s = 0` and every condition is a bound on a variable (a row `a_i · x ≤ b` is the bound
//! `s_i ≤ b`). Nonbasic variables sit at a finite bound, or at zero when free.

use std::ops::{Index, IndexMut, Range};

use super::num::Num;
use super::{BasisState as State, LpBasis};
use crate::rational::Rational;

/// A structural variable or the logical variable of a row. The structural ones come first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Var(u32);

impl Var {
    pub(super) const LOGICAL: u32 = 1 << 31;

    pub(crate) fn structural(j: usize) -> Var {
        Self::new(0, j)
    }

    pub(crate) fn logical(i: usize) -> Var {
        Self::new(1, i)
    }

    pub(crate) fn new(side: usize, i: usize) -> Var {
        assert!(i < Self::LOGICAL as usize);
        Var(i as u32 | (side as u32) << 31)
    }

    /// 0 for a structural variable, 1 for a logical one.
    pub(crate) fn side(self) -> usize {
        (self.0 >> 31) as usize
    }

    pub(crate) fn index(self) -> usize {
        (self.0 & !Self::LOGICAL) as usize
    }
}

/// A value for every structural and every logical variable.
#[derive(Clone, Debug, Default)]
pub(crate) struct PerVar<V>(pub(crate) [Vec<V>; 2]);

impl<V> Index<Var> for PerVar<V> {
    type Output = V;
    fn index(&self, v: Var) -> &V {
        &self.0[v.side()][v.index()]
    }
}

impl<V> IndexMut<Var> for PerVar<V> {
    fn index_mut(&mut self, v: Var) -> &mut V {
        &mut self.0[v.side()][v.index()]
    }
}

impl<V: Clone> PerVar<V> {
    pub(crate) fn filled(sizes: [usize; 2], value: V) -> Self {
        PerVar(sizes.map(|len| vec![value.clone(); len]))
    }

    pub(crate) fn fill(&mut self, value: V) {
        self.0.iter_mut().for_each(|side| side.fill(value.clone()));
    }

    pub(crate) fn sizes(&self) -> [usize; 2] {
        self.0.each_ref().map(Vec::len)
    }

    fn map<W>(&self, f: impl Fn(&V) -> W) -> PerVar<W> {
        PerVar(self.0.each_ref().map(|side| side.iter().map(&f).collect()))
    }
}

/// All variables of a program with so many structural and logical ones, in order.
pub(crate) fn variables(sizes: [usize; 2]) -> impl Iterator<Item = Var> {
    (0..2).flat_map(move |side| (0..sizes[side]).map(move |i| Var::new(side, i)))
}

/// A linear program in computational form (a minimization).
#[derive(Clone, Debug)]
pub(crate) struct Form<T> {
    /// Structural columns, compressed: column `j` is `index/value[start[j]..start[j + 1]]`.
    start: Vec<usize>,
    index: Vec<u32>,
    value: Vec<T>,
    pub(crate) cost: PerVar<T>,
    pub(crate) lower: PerVar<Option<T>>,
    pub(crate) upper: PerVar<Option<T>>,
}

impl<T: Num> Form<T> {
    /// A program without variables and rows.
    pub(crate) fn new() -> Self {
        Form {
            start: vec![0],
            index: Vec::new(),
            value: Vec::new(),
            cost: PerVar::default(),
            lower: PerVar::default(),
            upper: PerVar::default(),
        }
    }

    /// The coefficients of a program with `n` structural variables, whose rows list them by
    /// variable. [`Form::add_row`] and [`Form::add_variable`] are to follow, once for each.
    pub(crate) fn from_rows<'a>(
        n: usize,
        rows: impl Iterator<Item = &'a [(usize, T)]> + Clone,
    ) -> Self
    where
        T: 'a,
    {
        let mut form = Self::new();
        form.start.resize(n + 1, 0);
        for (j, _) in rows.clone().flatten() {
            form.start[j + 1] += 1;
        }
        for j in 0..n {
            form.start[j + 1] += form.start[j];
        }
        form.index.resize(form.start[n], 0);
        form.value.resize(form.start[n], T::zero());
        for side in 0..2 {
            let more = [n, rows.clone().count()][side];
            form.cost.0[side].reserve(more);
            form.lower.0[side].reserve(more);
            form.upper.0[side].reserve(more);
        }
        let mut next = form.start.clone();
        for (i, row) in (0u32..).zip(rows) {
            for (j, a) in row {
                let at = next[*j];
                form.index[at] = i;
                form.value[at] = a.clone();
                next[*j] += 1;
            }
        }
        form
    }

    fn add_var(&mut self, side: usize, cost: T, lower: Option<T>, upper: Option<T>) {
        self.cost.0[side].push(cost);
        self.lower.0[side].push(lower);
        self.upper.0[side].push(upper);
    }

    /// Adds the structural variable of the next column of [`Form::from_rows`].
    pub(crate) fn add_variable(&mut self, cost: T, lower: Option<T>, upper: Option<T>) {
        self.add_var(0, cost, lower, upper);
    }

    /// Adds a row, whose activity has the given bounds.
    pub(crate) fn add_row(&mut self, lower: Option<T>, upper: Option<T>) {
        self.add_var(1, T::zero(), lower, upper);
    }

    /// Adds a structural variable with its entries by row.
    pub(crate) fn add_column(
        &mut self,
        cost: T,
        lower: Option<T>,
        upper: Option<T>,
        entries: impl IntoIterator<Item = (u32, T)>,
    ) {
        for (i, a) in entries {
            self.index.push(i);
            self.value.push(a);
        }
        self.start.push(self.index.len());
        self.add_var(0, cost, lower, upper);
    }

    pub(crate) fn sizes(&self) -> [usize; 2] {
        self.cost.sizes()
    }

    /// The rows and values of the entries of all structural columns, one column after the other.
    pub(crate) fn entries(&self) -> (&[u32], &[T]) {
        (&self.index, &self.value)
    }

    /// Where the entries of structural column `j` are.
    pub(crate) fn column_range(&self, j: usize) -> Range<usize> {
        self.start[j]..self.start[j + 1]
    }

    pub(crate) fn column(&self, j: usize) -> (&[u32], &[T]) {
        let range = self.column_range(j);
        (&self.index[range.clone()], &self.value[range])
    }

    /// `y · a_j`.
    pub(crate) fn dot(&self, y: &[T], j: usize) -> T {
        let (rows, values) = self.column(j);
        let mut s = T::zero();
        for (&i, a) in rows.iter().zip(values) {
            s.add_mul(a, &y[i as usize]);
        }
        s
    }

    /// The value of a nonbasic variable, `None` for zero.
    pub(crate) fn bound(&self, v: Var, state: State) -> Option<&T> {
        match state {
            State::Lower => self.lower[v].as_ref(),
            State::Upper => self.upper[v].as_ref(),
            State::Free | State::Basic => None,
        }
    }

    /// The nonbasic state that a variable can take: `preferred` if its bound is finite, else the
    /// other bound, else zero.
    pub(crate) fn nonbasic(&self, v: Var, preferred: State) -> State {
        let (lower, upper) = (self.lower[v].is_some(), self.upper[v].is_some());
        match preferred {
            State::Upper if upper => State::Upper,
            _ if lower => State::Lower,
            _ if upper => State::Upper,
            _ => State::Free,
        }
    }

    /// Whether the bounds leave a variable a single value.
    pub(crate) fn is_fixed(&self, v: Var) -> bool {
        self.lower[v].is_some() && self.lower[v] == self.upper[v]
    }

    /// The directions in which a variable in this state can move: up (1), down (-1), both (2) or
    /// none (0), as a basic or a fixed one.
    pub(crate) fn moves(&self, v: Var, state: State) -> i8 {
        match state {
            _ if self.is_fixed(v) => 0,
            State::Basic => 0,
            State::Lower => 1,
            State::Upper => -1,
            State::Free => 2,
        }
    }
}

impl Form<Rational> {
    /// The same program in `f64`, `None` if a number is beyond its range.
    pub(crate) fn to_f64(&self) -> Option<Form<f64>> {
        let number = |v: &Rational| v.to_f64();
        let bound = |b: &Option<Rational>| b.as_ref().map(number);
        self.with_numbers(
            self.cost.map(number),
            self.lower.map(bound),
            self.upper.map(bound),
        )
    }

    /// The program with the same coefficients in `f64` and other costs and bounds, `None` if a number
    /// is beyond the range of `f64`.
    pub(crate) fn with_numbers(
        &self,
        cost: PerVar<f64>,
        lower: PerVar<Option<f64>>,
        upper: PerVar<Option<f64>>,
    ) -> Option<Form<f64>> {
        let form = Form {
            start: self.start.clone(),
            index: self.index.clone(),
            value: self.value.iter().map(Rational::to_f64).collect(),
            cost,
            lower,
            upper,
        };
        let numbers = form.value.iter().chain(form.cost.0.iter().flatten());
        let bounds = form.lower.0.iter().chain(&form.upper.0).flatten().flatten();
        let finite = numbers.chain(bounds).all(|x| x.is_finite());
        finite.then_some(form)
    }
}

/// The largest power of two that is not above `x > 0`.
fn power_of_two(x: f64) -> f64 {
    f64::from_bits(x.max(f64::MIN_POSITIVE).to_bits() & f64::INFINITY.to_bits())
}

/// What to multiply numbers with that go up to `largest`, so that it comes between 1 and `2^20`.
fn unit(largest: f64) -> f64 {
    if largest == 0.0 {
        return 1.0;
    }
    let size = power_of_two(largest);
    size.clamp(1.0, 1_048_576.0) / size
}

impl Form<f64> {
    /// Multiplies rows, columns, costs and bounds by powers of two, so that their numbers come near 1,
    /// which the tolerances of the simplex methods are made for. A basis is the same basis of the
    /// program as it was, and shows the same.
    ///
    /// Given a `start` with all values zero (see [`super::lift::Check::Refuted`]), what counts of the
    /// costs and the bounds is what is wrong at it, and that comes near 1 however small it is.
    pub(crate) fn balance(&mut self, start: Option<&LpBasis>) {
        let sizes @ [n, m] = self.sizes();
        // What to multiply the rows (logical) and the columns (structural) with.
        let mut factor = PerVar::filled(sizes, 1.0);
        let even = |a: &f64| (1.0 / 1024.0..=1024.0).contains(&a.abs());
        if !self.value.iter().all(even) {
            for side in [1, 0, 1, 0, 1, 0] {
                let mut range = vec![(f64::INFINITY, 0.0f64); [n, m][side]];
                for j in 0..n {
                    let (rows, values) = self.column(j);
                    for (&i, a) in rows.iter().zip(values) {
                        let at = [j, i as usize];
                        let size = a.abs() * factor.0[1 - side][at[1 - side]];
                        if size > 0.0 {
                            let (low, high) = &mut range[at[side]];
                            (*low, *high) = (low.min(size), high.max(size));
                        }
                    }
                }
                // The geometric mean of the smallest and the largest entry becomes 1.
                for (f, (low, high)) in factor.0[side].iter_mut().zip(range) {
                    if high > 0.0 {
                        *f = 1.0 / (low.sqrt() * high.sqrt());
                    }
                }
            }
            for v in variables(sizes) {
                factor[v] = power_of_two(factor[v]);
            }
            for j in 0..n {
                for e in self.column_range(j) {
                    self.value[e] *= factor.0[1][self.index[e] as usize] * factor.0[0][j];
                }
            }
        }
        // A column is multiplied by what its variable is divided by, and a row like its logical one.
        for v in variables(sizes) {
            let f = factor[v];
            let stretch = if v.side() == 0 { 1.0 / f } else { f };
            self.cost[v] *= f;
            for b in [&mut self.lower[v], &mut self.upper[v]] {
                *b = b.map(|b| b * stretch);
            }
        }
        let [cost, bound] = match start.map(|basis| self.errors(basis)) {
            Some([cost, bound]) if cost > 0.0 || bound > 0.0 => {
                let up = |error: f64| {
                    if error > 0.0 {
                        1.0 / power_of_two(error)
                    } else {
                        1.0
                    }
                };
                [up(cost), up(bound)]
            }
            _ => {
                let largest = |a: f64, b: &f64| a.max(b.abs());
                let costs = self.cost.0.iter().flatten();
                let bounds = self.lower.0.iter().chain(&self.upper.0).flatten().flatten();
                [
                    unit(costs.fold(0.0, largest)),
                    unit(bounds.fold(0.0, largest)),
                ]
            }
        };
        for v in variables(sizes) {
            self.cost[v] *= cost;
            for b in [&mut self.lower[v], &mut self.upper[v]] {
                *b = b.map(|b| b * bound);
            }
        }
    }

    /// The largest reduced cost with the wrong sign and the largest distance from a bound at a basis
    /// with all values zero, where the costs are the reduced costs.
    fn errors(&self, basis: &LpBasis) -> [f64; 2] {
        let states = basis.variables.iter().chain(&basis.constraints);
        let mut errors = [0.0f64; 2];
        for (v, &state) in variables(self.sizes()).zip(states) {
            let d = self.cost[v];
            let wrong = match self.moves(v, state) {
                1 => -d,
                -1 => d,
                2 => d.abs(),
                _ => 0.0,
            };
            errors[0] = errors[0].max(wrong);
            if state == State::Basic {
                let below = self.lower[v].unwrap_or(0.0);
                let above = -self.upper[v].unwrap_or(0.0);
                errors[1] = errors[1].max(below).max(above);
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::super::check_position;
    use super::*;

    #[test]
    fn variable_positions_do_not_overlap_the_side_bit() {
        let limit = 1usize << 31;
        check_position(limit - 1).unwrap();
        assert!(matches!(
            check_position(limit),
            Err(crate::Error::LimitExceeded(_))
        ));
        for side in 0..2 {
            let last = Var::new(side, limit - 1);
            assert_eq!((last.side(), last.index()), (side, limit - 1));
            assert!(std::panic::catch_unwind(|| Var::new(side, limit)).is_err());
        }
    }
}
