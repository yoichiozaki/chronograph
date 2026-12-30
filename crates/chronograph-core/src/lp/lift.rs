//! Exact solutions of the linear systems of a basis by p-adic lifting, and with them the check of a
//! basis that the floating-point simplex proposes.
//!
//! The check needs `B x = b` and `y B = c` in rational numbers. A factorization of `B` in rational
//! numbers gives them, but the numbers in it are determinants, with hundreds of digits even where
//! those of the solution are short. Dixon's method (1982) factors `B` modulo a prime `p` instead,
//! where every number is one word, and finds the digits of the solution in base `p` one by one: the
//! next digits are `d = B⁻¹ r mod p`, and what is left to solve for is `r ← (r - B d) / p`, which is
//! an integer vector with entries that stay short. Once there are enough digits, the numerators and
//! the common denominator follow by rational reconstruction. That they solve the system is certain,
//! not likely: `B x` and `b` agree modulo `p^k`, and numbers that differ by less than `p^k` and agree
//! modulo `p^k` are equal. Cook and Steffy (2011) found this the fastest way for the sparse systems of
//! exact linear programming.
//!
//! A basis that does not prove what is claimed is often close to one that does. [`check`] then returns
//! the program as seen from the exact solution at the basis, for another solve in floating point
//! ([`super::prove`]).

use std::cmp::Ordering;

use super::form::{Form, PerVar, Var, variables};
use super::lu::{Column, Factor, SparseVec};
use super::num::Field;
use super::{BasisState, LpBasis, Outcome};
use crate::bigint::{BigInt, ratio_to_f64};
use crate::cancel::{Ticker, poll_by};
use crate::rational::{Fractions, Rational};

/// The largest prime below `2^62`.
const P: u64 = (1 << 62) - 57;

/// `P⁻¹` modulo `2^64`, by Newton's iteration.
const P_INVERSE: u64 = {
    let mut x = P;
    let mut k = 0;
    while k < 5 {
        x = x.wrapping_mul(2u64.wrapping_sub(P.wrapping_mul(x)));
        k += 1;
    }
    x
};

/// `2^128` modulo `P`.
const R_SQUARED: u64 = {
    let r = (1u128 << 64) % P as u128;
    (r * r % P as u128) as u64
};

/// A residue modulo `P` in Montgomery's form: `x` stands for `x / 2^64`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Residue(u64);

/// `t / 2^64` modulo `P`, for `t < 2^64 P`.
fn reduce(t: u128) -> u64 {
    let q = (t as u64).wrapping_mul(P_INVERSE);
    let excess = ((u128::from(q) * u128::from(P)) >> 64) as u64;
    let (x, borrow) = ((t >> 64) as u64).overflowing_sub(excess);
    if borrow { x.wrapping_add(P) } else { x }
}

impl Residue {
    fn new(x: i128) -> Self {
        let x = x.rem_euclid(i128::from(P)) as u128;
        Residue(reduce(x * u128::from(R_SQUARED)))
    }

    /// The representative nearest to zero.
    fn digit(self) -> i64 {
        let x = reduce(u128::from(self.0));
        if x > P / 2 {
            x as i64 - P as i64
        } else {
            x as i64
        }
    }
}

impl Field for Residue {
    fn one() -> Self {
        Residue(reduce(u128::from(R_SQUARED)))
    }
    fn is_zero(&self) -> bool {
        self.0 == 0
    }
    fn add(&self, o: &Self) -> Self {
        let x = self.0 + o.0;
        Residue(if x >= P { x - P } else { x })
    }
    fn sub(&self, o: &Self) -> Self {
        let (x, borrow) = self.0.overflowing_sub(o.0);
        Residue(if borrow { x.wrapping_add(P) } else { x })
    }
    fn mul(&self, o: &Self) -> Self {
        Residue(reduce(u128::from(self.0) * u128::from(o.0)))
    }
    fn neg(&self) -> Self {
        Residue(if self.0 == 0 { 0 } else { P - self.0 })
    }
    /// By Fermat's little theorem.
    fn inverse(&self) -> Self {
        let (mut out, mut power, mut exponent) = (Self::one(), *self, P - 2);
        while exponent > 0 {
            if exponent & 1 == 1 {
                out = out.mul(&power);
            }
            power = power.mul(&power);
            exponent >>= 1;
        }
        out
    }
    fn sub_mul(&mut self, a: &Self, b: &Self) {
        *self = self.sub(&a.mul(b));
    }
    fn add_mul(&mut self, a: &Self, b: &Self) {
        *self = self.add(&a.mul(b));
    }
}

/// What a floating-point solve claims of its last basis.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Claim {
    Optimal,
    /// This basic variable is above its upper bound (or below its lower one), and nothing can move it
    /// there.
    Infeasible {
        basic: Var,
        above: bool,
    },
    /// This variable improves the objective without limit when it goes up (or down).
    Unbounded {
        entering: Var,
        up: bool,
    },
}

/// The integer coefficients of a system to solve by lifting, and what is left of its right-hand side:
/// words and 128-bit integers where they suffice, otherwise integers of any length.
trait Coefficient {
    type Rest;
    fn residue(rest: &Self::Rest) -> Residue;
    /// `rest -= a d`
    fn take(rest: &mut Self::Rest, a: &Self, d: i64);
    /// `rest += d`
    fn add(rest: &mut Self::Rest, d: i64);
    /// Divides a multiple of `P` by `P`.
    fn shift(rest: &mut Self::Rest);
}

impl Coefficient for i64 {
    type Rest = i128;

    fn residue(rest: &i128) -> Residue {
        Residue::new(*rest)
    }
    fn take(rest: &mut i128, a: &i64, d: i64) {
        *rest -= i128::from(*a) * i128::from(d);
    }
    fn add(rest: &mut i128, d: i64) {
        *rest += i128::from(d);
    }
    fn shift(rest: &mut i128) {
        *rest = quotient(*rest);
    }
}

impl Coefficient for BigInt {
    type Rest = BigInt;

    fn residue(rest: &BigInt) -> Residue {
        let (_, r) = rest.div_rem(&BigInt::from(P)).expect("a prime");
        Residue::new(r.to_i128().expect("a remainder of 62 bits"))
    }
    fn take(rest: &mut BigInt, a: &BigInt, d: i64) {
        *rest = &*rest - &(a * &BigInt::from(d));
    }
    fn add(rest: &mut BigInt, d: i64) {
        *rest = &*rest + &BigInt::from(d);
    }
    fn shift(rest: &mut BigInt) {
        *rest = rest.div_exact(&BigInt::from(P));
    }
}

/// Bits that a sum of absolute coefficients over a row or a column may have for the lifting in 128
/// bits: such a sum times a digit has 62 more.
const SHORT_SUM: u64 = 62;

/// A basis of a form whose rows are multiplied by what makes their coefficients integers.
pub(super) struct Lifting<'a> {
    form: &'a Form<Rational>,
    basis: &'a LpBasis,
    /// The factor of every row, and the coefficients of all structural columns times it. The logical
    /// variables are multiplied by it too, so that their columns stay `-e_i`.
    scale: Vec<BigInt>,
    value: Vec<BigInt>,
    /// The coefficients as words, if those of the basis and their sums are short enough.
    words: Option<Vec<i64>>,
    /// The bits of the largest sum of absolute coefficients over a row or a column of the basis.
    reach: u64,
    /// The basic variable of every row.
    head: Vec<Var>,
    lu: Factor<Residue>,
}

impl<'a> Lifting<'a> {
    /// `None` if the basis is singular modulo `P` or none at all.
    pub(super) fn new(form: &'a Form<Rational>, basis: &'a LpBasis) -> Option<Self> {
        let m = form.sizes()[1];
        let (rows, values) = form.entries();
        let ticker = Ticker::new();
        let mut scale = vec![BigInt::one(); m];
        for (&i, a) in rows.iter().zip(values) {
            ticker.tick();
            if !a.is_integer() {
                let s = &mut scale[i as usize];
                *s = std::mem::take(s).lcm(a.denom());
            }
        }
        let value: Vec<BigInt> = rows
            .iter()
            .zip(values)
            .map(|(&i, a)| {
                ticker.tick();
                a.times(&scale[i as usize]).into_owned()
            })
            .collect();
        let states = basis.variables.iter().chain(&basis.constraints);
        let head: Vec<Var> = variables(form.sizes())
            .zip(states)
            .filter(|(_, s)| **s == BasisState::Basic)
            .map(|(v, _)| v)
            .collect();
        if head.len() != m {
            return None;
        }
        // The columns modulo P, one after the other.
        let mut residues = Vec::new();
        for v in head.iter().filter(|v| v.side() == 0) {
            residues.extend(
                value[form.column_range(v.index())]
                    .iter()
                    .map(BigInt::residue),
            );
        }
        let mut from = 0;
        let columns: Vec<Column<'_, Residue>> = head
            .iter()
            .map(|v| match v.side() {
                0 => {
                    let rows = &rows[form.column_range(v.index())];
                    let to = from + rows.len();
                    let column = Column::Structural(rows, &residues[from..to]);
                    from = to;
                    column
                }
                _ => Column::Logical(v.index() as u32),
            })
            .collect();
        let mut lu = Factor::new(m);
        let row_of = lu.factorize(&columns).ok()?;
        let mut by_row = head.clone();
        for (v, r) in head.into_iter().zip(row_of) {
            by_row[r as usize] = v;
        }
        let mut lifting = Lifting {
            form,
            basis,
            scale,
            value,
            words: None,
            reach: 0,
            head: by_row,
            lu,
        };
        // A logical variable has one entry in its column and at most one in its row.
        let mut sums = vec![BigInt::one(); m];
        let mut largest = BigInt::one();
        for v in lifting.head.iter().filter(|v| v.side() == 0) {
            let mut sum = BigInt::one();
            for (i, a) in lifting.column(v.index()) {
                ticker.tick();
                sum = &sum + &a.abs();
                sums[i] = &sums[i] + &a.abs();
            }
            largest = largest.max(sum);
        }
        lifting.reach = sums.into_iter().fold(largest, BigInt::max).bits();
        if lifting.reach <= SHORT_SUM {
            // What is longer than a word is not in the basis.
            let word = |a: &BigInt| a.to_i64().unwrap_or(0);
            lifting.words = Some(lifting.value.iter().map(word).collect());
        }
        Some(lifting)
    }

    /// The basic variable of every row.
    pub(super) fn head(&self) -> &[Var] {
        &self.head
    }

    /// The scaled entries of structural column `j`.
    fn column(&self, j: usize) -> impl Iterator<Item = (usize, &BigInt)> {
        self.entries(&self.value, j)
    }

    /// Column `j` of coefficients that are stored like those of the form.
    fn entries<'v, C>(&'v self, value: &'v [C], j: usize) -> impl Iterator<Item = (usize, &'v C)> {
        let range = self.form.column_range(j);
        let rows = &self.form.entries().0[range.clone()];
        rows.iter().map(|&i| i as usize).zip(&value[range])
    }

    /// The `x` with `B x = b`, by row, or the `y` with `y B = b` if `transposed`.
    fn solve(&mut self, b: &[BigInt], transposed: bool) -> Fractions {
        let longest = b.iter().map(BigInt::bits).max().unwrap_or(0);
        // Taken out, so that it can change while the rest is read.
        let mut lu = std::mem::take(&mut self.lu);
        let x = match &self.words {
            Some(words) if longest <= 124 => {
                let b = b.iter().map(|b| b.to_i128().expect("124 bits"));
                self.lift(words, &mut lu, b.collect(), longest, transposed)
            }
            _ => self.lift(&self.value, &mut lu, b.to_vec(), longest, transposed),
        };
        self.lu = lu;
        x
    }

    /// Finds as many digits as it takes, for a right-hand side `rest` of at most `longest` bits.
    fn lift<C: Coefficient>(
        &self,
        value: &[C],
        lu: &mut Factor<Residue>,
        mut rest: Vec<C::Rest>,
        longest: u64,
        transposed: bool,
    ) -> Fractions {
        let m = self.head.len();
        let mut digits: Vec<Vec<i64>> = Vec::new();
        // Fewer than so many cannot be enough.
        let mut next_attempt = 2 + (longest / 62) as usize;
        let mut work = SparseVec::<Residue>::new(m);
        loop {
            poll_by(m);
            work.clear();
            for (i, r) in (0u32..).zip(&rest) {
                let r = C::residue(r);
                if !r.is_zero() {
                    work.insert(i, r);
                }
            }
            if transposed {
                lu.btran(&mut work, None);
            } else {
                lu.ftran(&mut work, None);
            }
            let mut d = vec![0i64; m];
            for (r, x) in work.iter() {
                d[r] = x.digit();
            }
            for (r, v) in self.head.iter().enumerate() {
                match (v.side(), transposed) {
                    (0, true) => {
                        for (i, a) in self.entries(value, v.index()) {
                            C::take(&mut rest[r], a, d[i]);
                        }
                    }
                    (0, false) if d[r] == 0 => {}
                    (0, false) => {
                        for (i, a) in self.entries(value, v.index()) {
                            C::take(&mut rest[i], a, d[r]);
                        }
                    }
                    (_, true) => C::add(&mut rest[r], d[v.index()]),
                    (_, false) => C::add(&mut rest[v.index()], d[r]),
                }
            }
            rest.iter_mut().for_each(C::shift);
            digits.push(d);
            if digits.len() == next_attempt {
                if let Some(x) = self.reconstruct(&digits, longest) {
                    return x;
                }
                next_attempt += next_attempt / 2 + 1;
            }
        }
    }

    /// The fractions with a common denominator that these digits are of, if there are enough.
    fn reconstruct(&self, digits: &[Vec<i64>], longest: u64) -> Option<Fractions> {
        let m = self.head.len();
        let p = BigInt::from(P);
        let modulus = digits.iter().fold(BigInt::one(), |power, _| &power * &p);
        // Numerators and denominator below 2^half have a unique residue, up to a common factor.
        let half = (modulus.bits() - 3) / 2;
        let mut denominator = BigInt::one();
        // The numerators for the denominator as it was then.
        let mut parts: Vec<(BigInt, BigInt)> = Vec::with_capacity(m);
        let ticker = Ticker::new();
        for r in 0..m {
            ticker.tick_by(digits.len());
            let mut x = number(digits, r);
            if !denominator.is_one() {
                x = symmetric(&(&x * &denominator), &modulus);
            }
            if x.bits() > half {
                let (n, d) = fraction(x, &modulus, half);
                denominator = &denominator * &d;
                if denominator.bits() > half {
                    return None;
                }
                x = n;
            }
            parts.push((x, denominator.clone()));
        }
        let mut length = 0;
        let numerators: Vec<BigInt> = parts
            .into_iter()
            .map(|(n, d)| {
                let n = if d == denominator || n.is_zero() {
                    n
                } else {
                    &n * &denominator.div_exact(&d)
                };
                length = length.max(n.bits());
                n
            })
            .collect();
        // Both sides of B x = b, times the denominator, are shorter than the modulus by more than a
        // bit, so they are equal.
        let sides = (length + self.reach).max(denominator.bits() + longest);
        (sides + 2 < modulus.bits()).then_some(Fractions {
            numerators,
            denominator,
        })
    }

    /// The same as [`Lifting::solve`] for rational numbers.
    fn solve_rational(&mut self, b: &[Rational], transposed: bool) -> Fractions {
        let b = Fractions::new(b.iter());
        let mut x = self.solve(&b.numerators, transposed);
        x.denominator = &x.denominator * &b.denominator;
        x
    }

    /// The same for the basis as it is, without the factors of the rows.
    pub(super) fn solve_unscaled(
        &mut self,
        mut b: Vec<Rational>,
        transposed: bool,
    ) -> Vec<Rational> {
        let factor = |s: &BigInt| Rational::from(s.clone());
        let logical = |v: &Var, x: &mut Rational, scale: &[BigInt]| {
            if v.side() == 1 && !x.is_zero() {
                *x = &*x / &factor(&scale[v.index()]);
            }
        };
        let rows = |x: &mut [Rational], scale: &[BigInt]| {
            for (x, s) in x.iter_mut().zip(scale).filter(|(_, s)| !s.is_one()) {
                *x = &*x * &factor(s);
            }
        };
        if transposed {
            for (v, b) in self.head.iter().zip(&mut b) {
                logical(v, b, &self.scale);
            }
        } else {
            rows(&mut b, &self.scale);
        }
        let x = self.solve_rational(&b, transposed);
        let numerators = x.numerators.into_iter();
        let mut x: Vec<Rational> = numerators.map(|n| fraction_of(n, &x.denominator)).collect();
        if transposed {
            rows(&mut x, &self.scale);
        } else {
            for (v, x) in self.head.iter().zip(&mut x) {
                logical(v, x, &self.scale);
            }
        }
        x
    }

    /// The values of the basic variables by row, where the others are at their bounds. Those of
    /// logical variables are times the factor of their row.
    fn basic_values(&mut self) -> Fractions {
        let mut b = vec![Rational::zero(); self.head.len()];
        let states = self.basis.variables.iter().chain(&self.basis.constraints);
        for (v, &s) in variables(self.form.sizes()).zip(states) {
            let Some(x) = self.form.bound(v, s).filter(|x| !x.is_zero()) else {
                continue;
            };
            let times = |a: &BigInt| x * &Rational::from(a.clone());
            if v.side() == 0 {
                for (i, a) in self.column(v.index()) {
                    b[i] = &b[i] - &times(a);
                }
            } else {
                b[v.index()] = &b[v.index()] + &times(&self.scale[v.index()]);
            }
        }
        self.solve_rational(&b, false)
    }

    /// The duals of the scaled rows.
    fn duals(&mut self) -> Fractions {
        let cost = |v: &Var| self.form.cost[*v].clone();
        let costs: Vec<Rational> = self.head.iter().map(cost).collect();
        self.solve_rational(&costs, true)
    }

    /// The number by which a value from [`Lifting::basic_values`] is divided.
    fn divisor(&self, x: &Fractions, v: Var) -> BigInt {
        if v.side() == 0 {
            x.denominator.clone()
        } else {
            &x.denominator * &self.scale[v.index()]
        }
    }

    /// Whether these values of the basic variables are within their bounds.
    fn is_feasible(&self, x: &Fractions) -> bool {
        self.head.iter().zip(&x.numerators).all(|(&v, n)| {
            let divisor = self.divisor(x, v);
            let within = |b: &Option<Rational>, outside: Ordering| match b {
                Some(b) => (n * b.denom()).cmp(&(b.numer() * &divisor)) != outside,
                None => true,
            };
            within(&self.form.lower[v], Ordering::Less)
                && within(&self.form.upper[v], Ordering::Greater)
        })
    }

    /// The values of the structural variables.
    fn structural_values(&self, x: &Fractions) -> Vec<Rational> {
        let mut out: Vec<Rational> = (self.basis.variables.iter().enumerate())
            .map(|(j, &s)| {
                let bound = self.form.bound(Var::structural(j), s);
                bound.cloned().unwrap_or_default()
            })
            .collect();
        for (v, n) in self.head.iter().zip(&x.numerators) {
            if v.side() == 0 {
                out[v.index()] = fraction_of(n.clone(), &x.denominator);
            }
        }
        out
    }

    /// `y a_j` times the denominator of `y`, a solution of a transposed system.
    fn price(&self, y: &Fractions, j: usize) -> BigInt {
        poll_by(self.form.column_range(j).len());
        self.column(j)
            .filter(|(i, _)| !y.numerators[*i].is_zero())
            .fold(BigInt::zero(), |s, (i, a)| &s + &(&y.numerators[i] * a))
    }

    /// The reduced cost of a nonbasic variable as a numerator and a positive denominator.
    fn reduced_cost(&self, y: &Fractions, v: Var) -> (BigInt, BigInt) {
        if v.side() == 0 {
            let c = &self.form.cost[v];
            let numerator =
                &(c.numer() * &y.denominator) - &(&self.price(y, v.index()) * c.denom());
            (numerator, &y.denominator * c.denom())
        } else {
            let i = v.index();
            (&y.numerators[i] * &self.scale[i], y.denominator.clone())
        }
    }

    /// A solution of a transposed system as multipliers of the rows as they are.
    fn multipliers(&self, y: &Fractions, sign: i64) -> Vec<Rational> {
        let sign = BigInt::from(sign);
        let rows = y.numerators.iter().zip(&self.scale);
        rows.map(|(n, s)| fraction_of(&(n * s) * &sign, &y.denominator))
            .collect()
    }

    /// The nonbasic variables with their states.
    fn nonbasic(&self) -> impl Iterator<Item = (Var, BasisState)> {
        let states = self.basis.variables.iter().chain(&self.basis.constraints);
        variables(self.form.sizes())
            .zip(states.copied())
            .filter(|(_, s)| *s != BasisState::Basic)
    }

    fn optimal(&self, x: &Fractions, y: &Fractions) -> Option<Outcome> {
        if !self.is_feasible(x) {
            return None;
        }
        let mut d = vec![Rational::zero(); self.basis.variables.len()];
        for (v, s) in self.nonbasic() {
            let (numerator, denominator) = self.reduced_cost(y, v);
            let sign = numerator.signum();
            let right = match s {
                _ if self.form.is_fixed(v) => true,
                BasisState::Lower => sign != Ordering::Less,
                BasisState::Upper => sign != Ordering::Greater,
                BasisState::Free | BasisState::Basic => sign == Ordering::Equal,
            };
            if !right {
                return None;
            }
            if v.side() == 0 {
                d[v.index()] = fraction_of(numerator, &denominator);
            }
        }
        Some(Outcome::Optimal {
            x: self.structural_values(x),
            y: self.multipliers(y, 1),
            d,
        })
    }

    /// Whether no point within the bounds satisfies `Σ y_i (a_i x - s_i) = 0`, which all solutions of
    /// `A x = s` do: the largest value of the left-hand side is negative.
    fn infeasible(&mut self, basic: Var, above: bool) -> Option<Outcome> {
        let r = self.head.iter().position(|&v| v == basic)?;
        let mut unit = vec![BigInt::zero(); self.head.len()];
        unit[r] = BigInt::one();
        let y = self.solve(&unit, true);
        let sign = if above { 1 } else { -1 };
        let mut largest = Rational::zero();
        for v in variables(self.form.sizes()) {
            let coefficient = if v.side() == 0 {
                self.price(&y, v.index())
            } else {
                -(&y.numerators[v.index()] * &self.scale[v.index()])
            };
            let coefficient = &coefficient * &BigInt::from(sign);
            let bound = match coefficient.signum() {
                Ordering::Equal => continue,
                Ordering::Greater => &self.form.upper[v],
                Ordering::Less => &self.form.lower[v],
            };
            largest = &largest + &(bound.as_ref()? * &Rational::from(coefficient));
        }
        largest.is_negative().then(|| Outcome::Infeasible {
            y: self.multipliers(&y, sign),
        })
    }

    fn unbounded(&mut self, x: &Fractions, entering: Var, up: bool) -> Option<Outcome> {
        let form = self.form;
        let limit = |v: Var, up: bool| {
            if up { &form.upper[v] } else { &form.lower[v] }
        };
        if self.head.contains(&entering) || limit(entering, up).is_some() || !self.is_feasible(x) {
            return None;
        }
        let mut column = vec![BigInt::zero(); self.head.len()];
        if entering.side() == 0 {
            for (i, a) in self.column(entering.index()) {
                column[i] = a.clone();
            }
        } else {
            column[entering.index()] = BigInt::from(-1);
        }
        let alpha = self.solve(&column, false);
        // The basic variables move against the column when the entering one goes up.
        let mut ray = vec![Rational::zero(); self.basis.variables.len()];
        if entering.side() == 0 {
            ray[entering.index()] = Rational::from(if up { 1 } else { -1 });
        }
        for (&v, n) in self.head.iter().zip(&alpha.numerators) {
            if n.is_zero() {
                continue;
            }
            if limit(v, n.is_negative() == up).is_some() {
                return None;
            }
            if v.side() == 0 {
                let rate = if up { -n } else { n.clone() };
                ray[v.index()] = fraction_of(rate, &alpha.denominator);
            }
        }
        let costs = ray.iter().zip(&form.cost.0[0]);
        let gain = costs.fold(Rational::zero(), |s, (d, c)| &s + &(d * c));
        gain.is_negative().then(|| Outcome::Unbounded {
            x: self.structural_values(x),
            ray,
        })
    }

    /// The program with the solution at the basis as its origin: every bound less the value there, and
    /// the reduced costs in place of the costs. Its solutions are those of the program less that one,
    /// and the values are exact to all digits of an `f64`, however close they are to the bounds.
    fn moved(&self, x: &Fractions, y: &Fractions) -> Option<Form<f64>> {
        let sizes = self.form.sizes();
        let mut cost = PerVar::filled(sizes, 0.0);
        let mut lower = PerVar::filled(sizes, None);
        let mut upper = PerVar::filled(sizes, None);
        for (v, s) in self.nonbasic() {
            let (numerator, denominator) = self.reduced_cost(y, v);
            cost[v] = ratio_to_f64(&numerator, &denominator);
            let value = self.form.bound(v, s).cloned().unwrap_or_default();
            lower[v] = self.form.lower[v].as_ref().map(|l| (l - &value).to_f64());
            upper[v] = self.form.upper[v].as_ref().map(|u| (u - &value).to_f64());
        }
        for (&v, n) in self.head.iter().zip(&x.numerators) {
            let divisor = self.divisor(x, v);
            let less = |b: &Rational| {
                let numerator = &(b.numer() * &divisor) - &(n * b.denom());
                ratio_to_f64(&numerator, &(&divisor * b.denom()))
            };
            lower[v] = self.form.lower[v].as_ref().map(less);
            upper[v] = self.form.upper[v].as_ref().map(less);
        }
        self.form.with_numbers(cost, lower, upper)
    }
}

/// `n / d` for `d > 0`.
fn fraction_of(n: BigInt, d: &BigInt) -> Rational {
    if n.is_zero() {
        return Rational::zero();
    }
    Rational::new(n, d.clone()).expect("a denominator")
}

/// `x / P` for a multiple `x` of `P`.
fn quotient(x: i128) -> i128 {
    if x == 0 {
        return 0;
    }
    if x.unsigned_abs() < 1 << 124 {
        // The quotient has at most 63 bits, and those follow from the lowest bits of x.
        return i128::from((x as u64).wrapping_mul(P_INVERSE) as i64);
    }
    x / i128::from(P)
}

/// The number with these digits at a position, the lowest digits first.
fn number(digits: &[Vec<i64>], r: usize) -> BigInt {
    BigInt::from_digits(digits.iter().rev().map(|d| d[r]), P)
}

/// The representative of `x` modulo `modulus` nearest to zero.
fn symmetric(x: &BigInt, modulus: &BigInt) -> BigInt {
    let (_, r) = x.div_rem(modulus).expect("a positive modulus");
    let twice = r.shl(1);
    if twice.abs() <= *modulus {
        r
    } else if r.is_negative() {
        &r + modulus
    } else {
        &r - modulus
    }
}

/// `n` and `d > 0` with `n = d x` modulo `modulus`, `n` of at most `half` bits: the first such pair of
/// the extended Euclidean algorithm, which is the only one, up to a common factor, with an equally
/// short `d` if there is one.
fn fraction(x: BigInt, modulus: &BigInt, half: u64) -> (BigInt, BigInt) {
    let (mut a, mut b) = (modulus.clone(), x);
    let (mut s, mut t) = (BigInt::zero(), BigInt::one());
    while b.bits() > half {
        let (q, r) = a.div_rem(&b).expect("a nonzero divisor");
        (a, b) = (b, r);
        let next = &s - &(&q * &t);
        (s, t) = (t, next);
    }
    if t.is_negative() { (-b, -t) } else { (b, t) }
}

/// What the exact solution at a basis shows.
pub(crate) enum Check {
    /// What was claimed, with the outcome.
    Proved(Outcome),
    /// Something else. The program as seen from that solution (see [`Lifting::moved`]).
    Refuted(Form<f64>),
}

/// Checks in exact arithmetic whether `basis` proves `claim`. `None` if it is no basis, or a number of
/// the program is beyond the range of `f64` when it does not.
pub(crate) fn check(form: &Form<Rational>, basis: &LpBasis, claim: Claim) -> Option<Check> {
    let mut lifting = Lifting::new(form, basis)?;
    if let Claim::Infeasible { basic, above } = claim
        && let Some(outcome) = lifting.infeasible(basic, above)
    {
        return Some(Check::Proved(outcome));
    }
    let x = lifting.basic_values();
    if let Claim::Unbounded { entering, up } = claim
        && let Some(outcome) = lifting.unbounded(&x, entering, up)
    {
        return Some(Check::Proved(outcome));
    }
    let y = lifting.duals();
    match lifting.optimal(&x, &y) {
        Some(outcome) => Some(Check::Proved(outcome)),
        None => lifting.moved(&x, &y).map(Check::Refuted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;
    use crate::lp::simplex::{End, Simplex};

    /// A number of one of several kinds: a small integer, a fraction, or one that is too long for the
    /// arithmetic in words.
    fn number(rng: &mut Rng, kind: u64) -> Rational {
        let mut small = || rng.below(13) as i64 - 6;
        let x = Rational::from(small());
        match kind {
            0 => x,
            1 => &x / &Rational::from(small().abs() + 1),
            _ => {
                let long = "123456789012345678901234567890"
                    .parse::<Rational>()
                    .unwrap();
                &(&x * &long) + &Rational::from(small())
            }
        }
    }

    /// A random program with `m` rows and `n` columns, and a random basis of it.
    fn program(rng: &mut Rng, m: usize, n: usize, kind: u64) -> (Form<Rational>, LpBasis) {
        let mut form = Form::new();
        let bounds = |rng: &mut Rng| {
            let low = number(rng, kind);
            let range = Rational::from(rng.below(4) as i64);
            match rng.below(5) {
                0 => (None, None),
                1 => (Some(low), None),
                2 => (None, Some(low)),
                _ => (Some(low.clone()), Some(&low + &range)),
            }
        };
        for _ in 0..m {
            let (lower, upper) = bounds(rng);
            form.add_row(lower, upper);
        }
        for _ in 0..n {
            let (lower, upper) = bounds(rng);
            let entries: Vec<(u32, Rational)> = (0..m as u32)
                .map(|i| {
                    (
                        i,
                        [number(rng, kind), Rational::zero()][rng.below(2) as usize].clone(),
                    )
                })
                .filter(|(_, a)| !a.is_zero())
                .collect();
            form.add_column(number(rng, kind), lower, upper, entries);
        }
        let mut states: Vec<BasisState> = variables([n, m])
            .map(|v| {
                let preferred = [BasisState::Lower, BasisState::Upper][rng.below(2) as usize];
                form.nonbasic(v, preferred)
            })
            .collect();
        for k in rng.sample(n + m, m) {
            states[k] = BasisState::Basic;
        }
        let constraints = states.split_off(n);
        let basis = LpBasis {
            variables: states,
            constraints,
        };
        (form, basis)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
    }

    /// The solutions of the systems of a basis equal those of its factorization in rational numbers,
    /// whether the check proves the basis or moves the program there.
    #[test]
    fn solutions_match_the_rational_factorization() {
        let mut rng = Rng::new(17);
        let mut seen = [[0; 2]; 3];
        for case in 0..900 {
            let kind = case % 3;
            let (m, n) = (rng.below(7) as usize + 1, rng.below(8) as usize);
            let (form, mut basis) = program(&mut rng, m, n, kind);
            let mut exact = Simplex::new(form.clone(), Some(&basis));
            let optimal = case % 2 == 0 && exact.solve(None) == End::Optimal;
            if optimal {
                basis = exact.basis();
            }
            let exact = Simplex::new(form.clone(), Some(&basis));
            let Some(answer) = check(&form, &basis, Claim::Optimal) else {
                assert!(
                    exact.work.repairs > 0,
                    "case {case}: a basis without a factor"
                );
                continue;
            };
            assert_eq!(exact.work.repairs, 0, "case {case}: a singular basis");
            let (x, y) = (exact.values(), exact.duals());
            match answer {
                Check::Proved(Outcome::Optimal { x: x2, y: y2, d }) => {
                    assert_eq!((x2.as_slice(), y2.as_slice()), (x.as_slice(), y));
                    for (j, d) in d.iter().enumerate() {
                        assert_eq!(*d, exact.reduced_cost(j), "case {case}");
                    }
                    seen[kind as usize][0] += 1;
                }
                Check::Proved(other) => panic!("case {case}: {other:?}"),
                Check::Refuted(moved) => {
                    assert!(!optimal, "case {case}: an optimal basis was refuted");
                    for v in variables([n, m]) {
                        let i = v.index();
                        let (value, d) = if v.side() == 0 {
                            (x[i].clone(), exact.reduced_cost(i))
                        } else {
                            let row = (0..n).fold(Rational::zero(), |s, j| {
                                let (rows, values) = form.column(j);
                                let at = rows.iter().position(|&r| r as usize == i);
                                at.map_or(s.clone(), |at| &s + &(&values[at] * &x[j]))
                            });
                            (row, y[i].clone())
                        };
                        assert!(
                            close(moved.cost[v], d.to_f64()),
                            "case {case}: cost of {v:?}"
                        );
                        for (got, bound) in [
                            (moved.lower[v], &form.lower[v]),
                            (moved.upper[v], &form.upper[v]),
                        ] {
                            let expected = bound.as_ref().map(|b| (b - &value).to_f64());
                            assert_eq!(got.is_some(), expected.is_some());
                            let equal = got.zip(expected).is_none_or(|(a, b)| close(a, b));
                            assert!(equal, "case {case}: {v:?} {got:?} {expected:?}");
                        }
                    }
                    seen[kind as usize][1] += 1;
                }
            }
        }
        assert!(seen.iter().flatten().all(|&k| k >= 10), "{seen:?}");
    }

    /// Whatever is claimed of whatever basis, only what is true gets proved.
    #[test]
    fn false_claims_are_never_proved() {
        let mut rng = Rng::new(23);
        let mut proved = [0; 3];
        for case in 0..600 {
            let (m, n) = (rng.below(4) as usize + 1, rng.below(5) as usize + 1);
            let (form, basis) = program(&mut rng, m, n, case % 3);
            let end = Simplex::new(form.clone(), None).solve(None);
            let mut claims = vec![Claim::Optimal];
            for v in variables([n, m]) {
                for up in [false, true] {
                    claims.push(Claim::Infeasible {
                        basic: v,
                        above: up,
                    });
                    claims.push(Claim::Unbounded { entering: v, up });
                }
            }
            for claim in claims {
                let kind = match check(&form, &basis, claim) {
                    Some(Check::Proved(Outcome::Optimal { .. })) => {
                        assert_eq!(end, End::Optimal, "case {case}: {claim:?}");
                        0
                    }
                    Some(Check::Proved(Outcome::Infeasible { .. })) => {
                        assert!(
                            matches!(end, End::Infeasible { .. }),
                            "case {case}: {claim:?}"
                        );
                        1
                    }
                    Some(Check::Proved(Outcome::Unbounded { .. })) => {
                        assert!(
                            matches!(end, End::Unbounded { .. }),
                            "case {case}: {claim:?}"
                        );
                        2
                    }
                    _ => continue,
                };
                proved[kind] += 1;
            }
        }
        assert!(proved.iter().all(|&k| k >= 40), "{proved:?}");
    }
}
