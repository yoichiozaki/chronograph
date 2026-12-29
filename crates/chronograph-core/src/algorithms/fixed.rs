//! Exact sums of finite floats and 64-bit integers.
//!
//! Every finite `f64` is an integer multiple of a power of two, so sums and differences of floats
//! are exact as integers that count units of the lowest set bit of any of them. [`Scale`]
//! finds that unit and the width that a bounded number of terms needs, and [`with_exact!`]
//! runs a function on the narrowest type that has it: a machine integer for costs of similar
//! magnitude, up to 2304 bits for the whole range of `f64`.

use std::cmp::Ordering;

use super::portable::times_pow2;
use crate::bigint::BigInt;

/// A signed integer that counts units of `2^lsb` (see [`Scale`]).
pub(super) trait Exact: Copy + Ord {
    fn zero() -> Self;
    /// `m · 2^shift`.
    fn from_parts(m: i64, shift: u32) -> Self;
    fn add(self, other: Self) -> Self;
    fn sub(self, other: Self) -> Self;
    /// `(x, shift)` with `x · 2^shift` the nearest number with the 53 bits of a float (ties to even).
    fn rounded(self) -> (f64, u32);
}

macro_rules! machine_integers {
    ($($t:ty),*) => {$(
        impl Exact for $t {
            fn zero() -> Self {
                0
            }
            fn from_parts(m: i64, shift: u32) -> Self {
                <$t>::from(m) << shift
            }
            fn add(self, other: Self) -> Self {
                self.wrapping_add(other)
            }
            fn sub(self, other: Self) -> Self {
                self.wrapping_sub(other)
            }
            fn rounded(self) -> (f64, u32) {
                (self as f64, 0)
            }
        }
    )*};
}
machine_integers!(i64, i128);

/// A two's-complement integer of `64 N` bits, least significant word first.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Wide<const N: usize>([u64; N]);

impl<const N: usize> Wide<N> {
    fn negate(self) -> Self {
        let mut out = [0u64; N];
        let mut carry = true;
        for (o, &w) in out.iter_mut().zip(&self.0) {
            let (x, c) = (!w).overflowing_add(u64::from(carry));
            *o = x;
            carry = c;
        }
        Wide(out)
    }
}

impl<const N: usize> Ord for Wide<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        // The top word carries the sign; the lower words compare as unsigned digits.
        (self.0[N - 1] as i64)
            .cmp(&(other.0[N - 1] as i64))
            .then_with(|| {
                self.0[..N - 1]
                    .iter()
                    .rev()
                    .cmp(other.0[..N - 1].iter().rev())
            })
    }
}

impl<const N: usize> PartialOrd for Wide<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Exact for Wide<N> {
    fn zero() -> Self {
        Wide([0; N])
    }
    fn from_parts(m: i64, shift: u32) -> Self {
        let mut out = [0u64; N];
        let (word, bit) = ((shift / 64) as usize, shift % 64);
        let magnitude = m.unsigned_abs();
        out[word] = magnitude << bit;
        if bit > 0 && word + 1 < N {
            out[word + 1] = magnitude >> (64 - bit);
        }
        if m < 0 { Wide(out).negate() } else { Wide(out) }
    }
    fn add(self, other: Self) -> Self {
        let mut out = [0u64; N];
        let mut carry = false;
        for (i, o) in out.iter_mut().enumerate() {
            let (x, c1) = self.0[i].overflowing_add(other.0[i]);
            let (y, c2) = x.overflowing_add(u64::from(carry));
            *o = y;
            carry = c1 || c2;
        }
        Wide(out)
    }
    fn sub(self, other: Self) -> Self {
        self.add(other.negate())
    }
    fn rounded(self) -> (f64, u32) {
        let negative = (self.0[N - 1] as i64) < 0;
        let words = if negative { self.negate().0 } else { self.0 };
        let top = words.iter().rposition(|&w| w != 0).unwrap_or(0);
        let (mut head, mut shift) = (words[top], 0);
        if top > 0 {
            // The highest 64 bits, the last of which also stands for any bit below them.
            let zeros = head.leading_zeros();
            let next = words[top - 1];
            head = (head << zeros) | next.checked_shr(64 - zeros).unwrap_or(0);
            head |= u64::from(next << zeros != 0 || words[..top - 1].iter().any(|&w| w != 0));
            shift = 64 * top as u32 - zeros;
        }
        let x = head as f64;
        (if negative { -x } else { x }, shift)
    }
}

/// Calls `f::<T>(args)` with the narrowest [`Exact`] type that holds `bits` signed bits.
macro_rules! with_exact {
    ($bits:expr, $f:ident($($arg:expr),* $(,)?)) => {
        match $bits {
            0..=64 => $f::<i64>($($arg),*),
            65..=128 => $f::<i128>($($arg),*),
            129..=256 => $f::<$crate::algorithms::fixed::Wide<4>>($($arg),*),
            257..=1024 => $f::<$crate::algorithms::fixed::Wide<16>>($($arg),*),
            _ => $f::<$crate::algorithms::fixed::Wide<36>>($($arg),*),
        }
    };
}
pub(super) use with_exact;

/// A finite nonzero `x` as `m · 2^e` with an odd `m`.
fn parts(x: f64) -> (i64, i32) {
    let bits = x.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (m, e) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), exponent - 1075)
    };
    let zeros = m.trailing_zeros();
    let m = (m >> zeros) as i64;
    (if x < 0.0 { -m } else { m }, e + zeros as i32)
}

/// The unit `2^lsb` in which finite numbers are integers, the lowest set bit of any of them,
/// and the signed bits that sums of a given number of them need.
pub(super) struct Scale {
    lsb: i32,
    pub(super) bits: u32,
}

impl Scale {
    /// The scale of `numbers` (infinities are skipped) for sums whose magnitude is at most
    /// `terms` times the largest of them.
    pub(super) fn of(numbers: impl IntoIterator<Item = f64>, terms: u128) -> Scale {
        let (mut lsb, mut top) = (i32::MAX, i32::MIN);
        for x in numbers {
            if x != 0.0 && x.is_finite() {
                let (m, e) = parts(x);
                lsb = lsb.min(e);
                top = top.max(e + (64 - m.unsigned_abs().leading_zeros()) as i32);
            }
        }
        if lsb == i32::MAX {
            return Scale { lsb: 0, bits: 2 };
        }
        // |x| < 2^top, so the sums count fewer than 2^(top - lsb) · terms units.
        let bits = (top - lsb) as u32 + (128 - terms.leading_zeros()) + 1;
        Scale { lsb, bits }
    }

    /// A finite number of this scale as `(m, shift)`: `m · 2^shift` units.
    pub(super) fn split(&self, x: f64) -> (i64, u32) {
        if x == 0.0 {
            return (0, 0);
        }
        let (m, e) = parts(x);
        (m, (e - self.lsb) as u32)
    }

    /// A finite number of this scale in units.
    pub(super) fn to<T: Exact>(&self, x: f64) -> T {
        let (m, shift) = self.split(x);
        T::from_parts(m, shift)
    }

    /// The largest number of units not above `limit`, `None` if every sum is below it. For any
    /// `limit` but NaN.
    pub(super) fn floor<T: Exact>(&self, limit: f64) -> Option<T> {
        if limit == 0.0 {
            return Some(T::zero());
        }
        if limit.is_infinite() {
            return (limit < 0.0).then(|| self.lowest());
        }
        let (m, e) = parts(limit);
        let top = e + (64 - m.unsigned_abs().leading_zeros()) as i32;
        if top - self.lsb >= self.bits as i32 {
            return (m < 0).then(|| self.lowest());
        }
        let shift = e - self.lsb;
        Some(if shift >= 0 {
            T::from_parts(m, shift as u32)
        } else {
            // An arithmetic shift rounds down.
            T::from_parts(m >> (-shift).min(63), 0)
        })
    }

    /// [`Scale::floor`] of an integer, which no float needs to hold.
    pub(super) fn floor_integer<T: Exact>(&self, limit: &BigInt) -> Option<T> {
        let units = if self.lsb <= 0 {
            limit.shl(u64::from(self.lsb.unsigned_abs()))
        } else {
            let unit = BigInt::one().shl(self.lsb as u64);
            let (quotient, rest) = limit.div_rem(&unit).expect("a power of two");
            if rest.is_negative() {
                &quotient - &BigInt::one()
            } else {
                quotient
            }
        };
        if units.bits() >= u64::from(self.bits) {
            return units.is_negative().then(|| self.lowest());
        }
        let (negative, bytes) = units.to_le_bytes();
        let mut magnitude = T::zero();
        for (i, chunk) in bytes.chunks(4).enumerate() {
            let digit = chunk.iter().rev().fold(0, |d, &b| d << 8 | i64::from(b));
            magnitude = magnitude.add(T::from_parts(digit, 32 * i as u32));
        }
        Some(if negative {
            T::zero().sub(magnitude)
        } else {
            magnitude
        })
    }

    /// The nearest float to `units`, which must be a whole number; infinite beyond the range of floats.
    pub(super) fn whole_to_f64<T: Exact>(&self, units: T) -> f64 {
        let (x, shift) = units.rounded();
        times_pow2(x, i64::from(shift) + i64::from(self.lsb))
    }

    /// Below every sum of this scale.
    fn lowest<T: Exact>(&self) -> T {
        T::from_parts(-1, self.bits - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;
    use crate::rational::Rational;

    /// Sums and comparisons in the type that `scale` chooses, for `check`.
    fn sums<T: Exact>(numbers: &[f64], limits: &[f64], scale: &Scale) {
        let exact = |x: f64| Rational::from_f64(x).unwrap();
        let mut total = (T::zero(), Rational::zero());
        let mut seen = vec![total.clone()];
        for (i, &x) in numbers.iter().enumerate() {
            total = if i % 3 == 0 {
                (total.0.sub(scale.to(x)), &total.1 - &exact(x))
            } else {
                (total.0.add(scale.to(x)), &total.1 + &exact(x))
            };
            seen.push(total.clone());
        }
        for (a, x) in &seen {
            for (b, y) in &seen {
                assert_eq!(a.cmp(b), x.cmp(y), "{x} {y}");
            }
            for &limit in limits {
                let below = match scale.floor::<T>(limit) {
                    None => true,
                    Some(l) => *a <= l,
                };
                assert_eq!(below, *x <= exact(limit), "{x} <= {limit:e}");
                // Integers next to the limit, most of which are no floats.
                let near = exact(limit.trunc());
                for step in [-1, 0, 1] {
                    let whole = near.numer() + &BigInt::from(step);
                    let below = scale.floor_integer::<T>(&whole).is_none_or(|l| *a <= l);
                    let whole = Rational::from_integer(whole);
                    assert_eq!(below, *x <= whole, "{x} <= {whole}");
                }
            }
            if x.is_integer() {
                assert_eq!(scale.whole_to_f64(*a), x.to_f64(), "{x}");
            }
        }
    }

    #[test]
    fn sums_compare_as_rationals_at_every_width() {
        let mut rng = Rng::new(281);
        let mut widths = std::collections::BTreeSet::new();
        for (low, high) in [(0, 8), (-52, 0), (-150, 30), (-500, 40), (-1074, 970)] {
            for _ in 0..30 {
                let mut draw = |k: usize| -> Vec<f64> {
                    (0..k)
                        .map(|_| {
                            let e = low + rng.below((high - low + 1) as u64) as i64;
                            let m = rng.below(1 << 20) as f64 - (1 << 19) as f64;
                            super::super::portable::times_pow2(m, e)
                        })
                        .collect()
                };
                let numbers = draw(12);
                let mut limits = draw(6);
                limits.extend([0.0, 1e-320, -1e-320, f64::MAX, f64::MIN]);
                let scale = Scale::of(numbers.iter().copied(), 12);
                widths.insert(match scale.bits {
                    0..=64 => 1,
                    65..=128 => 2,
                    129..=256 => 4,
                    257..=1024 => 16,
                    _ => 36,
                });
                with_exact!(scale.bits, sums(&numbers, &limits, &scale));
            }
        }
        assert_eq!(widths.into_iter().collect::<Vec<_>>(), [1, 2, 4, 16, 36]);
    }
}
