//! The numbers of the simplex engine: `f64` for the guiding solve and [`Rational`] for the exact one,
//! and for factorizations also the residues modulo a prime (see [`super::lift`]). Tolerances only
//! exist for `f64`; the exact types compare exactly.

use std::cmp::Ordering;
use std::fmt;

use crate::rational::Rational;

/// What a factorization computes with. The default value is zero.
pub(crate) trait Field: Clone + Default + fmt::Debug + PartialEq {
    fn one() -> Self;
    fn is_zero(&self) -> bool;
    fn add(&self, o: &Self) -> Self;
    fn sub(&self, o: &Self) -> Self;
    fn mul(&self, o: &Self) -> Self;
    fn neg(&self) -> Self;
    /// `1 / self`, for a nonzero value.
    fn inverse(&self) -> Self;
    /// `self -= a * b`
    fn sub_mul(&mut self, a: &Self, b: &Self);
    /// `self += a * b`
    fn add_mul(&mut self, a: &Self, b: &Self);

    fn zero() -> Self {
        Self::default()
    }

    /// Whether the value is zero, for `f64` also if it is what rounding left of zero.
    fn is_negligible(&self) -> bool {
        self.is_zero()
    }

    /// The size that makes a good pivot: exact numbers are all alike.
    fn magnitude(&self) -> f64 {
        1.0
    }

    /// The cost of computing with the value: its length in bits for rationals.
    fn length(&self) -> u64 {
        0
    }
}

/// The ordered numbers of the simplex methods.
pub(crate) trait Num: Field {
    /// Whether comparisons are exact (no tolerances).
    const EXACT: bool;
    fn sign(&self) -> Ordering;
    fn cmp(&self, o: &Self) -> Ordering;
    /// The value as an `f64` (heuristics only).
    fn approx(&self) -> f64;
    /// The number with the value of a finite `f64`.
    fn from_f64(x: f64) -> Self;

    fn div(&self, o: &Self) -> Self {
        self.mul(&o.inverse())
    }

    fn abs(&self) -> Self {
        if self.sign() == Ordering::Less {
            self.neg()
        } else {
            self.clone()
        }
    }
}

impl Field for f64 {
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
    fn mul(&self, o: &Self) -> Self {
        self * o
    }
    fn neg(&self) -> Self {
        -self
    }
    fn inverse(&self) -> Self {
        1.0 / self
    }
    fn sub_mul(&mut self, a: &Self, b: &Self) {
        *self -= a * b;
    }
    fn add_mul(&mut self, a: &Self, b: &Self) {
        *self += a * b;
    }
    fn is_negligible(&self) -> bool {
        f64::abs(*self) < 1e-14
    }
    fn magnitude(&self) -> f64 {
        f64::abs(*self)
    }
}

impl Num for f64 {
    const EXACT: bool = false;

    fn sign(&self) -> Ordering {
        self.partial_cmp(&0.0).unwrap_or(Ordering::Equal)
    }
    fn cmp(&self, o: &Self) -> Ordering {
        self.total_cmp(o)
    }
    fn approx(&self) -> f64 {
        *self
    }
    fn from_f64(x: f64) -> Self {
        x
    }
    fn div(&self, o: &Self) -> Self {
        self / o
    }
    fn abs(&self) -> Self {
        f64::abs(*self)
    }
}

impl Field for Rational {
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
    fn mul(&self, o: &Self) -> Self {
        self * o
    }
    fn neg(&self) -> Self {
        -self
    }
    fn inverse(&self) -> Self {
        self.recip().expect("a nonzero number")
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
    fn length(&self) -> u64 {
        self.numer().bits() + self.denom().bits()
    }
}

impl Num for Rational {
    const EXACT: bool = true;

    fn sign(&self) -> Ordering {
        self.signum()
    }
    fn cmp(&self, o: &Self) -> Ordering {
        Ord::cmp(self, o)
    }
    fn approx(&self) -> f64 {
        self.to_f64()
    }
    fn from_f64(x: f64) -> Self {
        Rational::from_f64(x).expect("a finite number")
    }
}
