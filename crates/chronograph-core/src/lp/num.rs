//! The two number types the simplex engine runs on: `f64` for the guiding solve and
//! [`Rational`] for the exact one. Tolerances only exist for `f64`; the exact type compares
//! exactly.

use std::cmp::Ordering;
use std::fmt;

use crate::rational::Rational;

/// Arithmetic the factorization and the simplex need.
pub(crate) trait Num: Clone + fmt::Debug + PartialEq {
    /// Whether comparisons are exact (no tolerances).
    const EXACT: bool;
    fn zero() -> Self;
    fn one() -> Self;
    fn is_zero(&self) -> bool;
    fn add(&self, o: &Self) -> Self;
    fn sub(&self, o: &Self) -> Self;
    fn div(&self, o: &Self) -> Self;
    fn neg(&self) -> Self;
    /// `self -= a * b`; for `f64` a result that is only cancellation noise becomes zero.
    fn sub_mul(&mut self, a: &Self, b: &Self);
    /// `self += a * b`, with the same noise rule.
    fn add_mul(&mut self, a: &Self, b: &Self);
    fn sign(&self) -> Ordering;
    fn cmp(&self, o: &Self) -> Ordering;
    /// The value as an `f64` (heuristics only).
    fn approx(&self) -> f64;
    /// The cost of computing with the value: its size in bits for rationals (pivot choice keeps
    /// numbers small), 0 for `f64`.
    fn size(&self) -> u64;
}

/// `x + y`, or zero when that is only cancellation noise. The comparison is strict so that an
/// overflow (`inf < inf` is false) stays infinite, for the simplex to notice.
fn sum(x: f64, y: f64) -> f64 {
    let r = x + y;
    if r.abs() < 1e-14 * x.abs().max(y.abs()) {
        0.0
    } else {
        r
    }
}

impl Num for f64 {
    const EXACT: bool = false;

    fn zero() -> Self {
        0.0
    }
    fn one() -> Self {
        1.0
    }
    fn is_zero(&self) -> bool {
        *self == 0.0
    }
    fn add(&self, o: &Self) -> Self {
        self + o
    }
    fn sub(&self, o: &Self) -> Self {
        self - o
    }
    fn div(&self, o: &Self) -> Self {
        self / o
    }
    fn neg(&self) -> Self {
        -self
    }
    fn sub_mul(&mut self, a: &Self, b: &Self) {
        *self = sum(*self, -(a * b));
    }
    fn add_mul(&mut self, a: &Self, b: &Self) {
        *self = sum(*self, a * b);
    }
    fn sign(&self) -> Ordering {
        self.partial_cmp(&0.0).unwrap_or(Ordering::Equal)
    }
    fn cmp(&self, o: &Self) -> Ordering {
        self.total_cmp(o)
    }
    fn approx(&self) -> f64 {
        *self
    }
    fn size(&self) -> u64 {
        0
    }
}

impl Num for Rational {
    const EXACT: bool = true;

    fn zero() -> Self {
        Rational::zero()
    }
    fn one() -> Self {
        Rational::one()
    }
    fn is_zero(&self) -> bool {
        Rational::is_zero(self)
    }
    fn add(&self, o: &Self) -> Self {
        self + o
    }
    fn sub(&self, o: &Self) -> Self {
        self - o
    }
    fn div(&self, o: &Self) -> Self {
        self / o
    }
    fn neg(&self) -> Self {
        -self
    }
    fn sub_mul(&mut self, a: &Self, b: &Self) {
        if a.is_zero() || b.is_zero() {
            return;
        }
        *self = &*self - &(a * b);
    }
    fn add_mul(&mut self, a: &Self, b: &Self) {
        if a.is_zero() || b.is_zero() {
            return;
        }
        *self = &*self + &(a * b);
    }
    fn sign(&self) -> Ordering {
        self.signum()
    }
    fn cmp(&self, o: &Self) -> Ordering {
        Ord::cmp(self, o)
    }
    fn approx(&self) -> f64 {
        self.to_f64()
    }
    fn size(&self) -> u64 {
        self.numer().bits() + self.denom().bits()
    }
}
