//! Exact rational numbers on [`BigInt`].
//!
//! A [`Rational`] is always in lowest terms with a positive denominator, so equality, hashing and
//! ordering are those of the represented number. Operations on values whose numerator and
//! denominator fit an `i64` run on 128-bit integers without allocating; larger ones fall back to
//! [`BigInt`] arithmetic. Sums and products cancel common factors before multiplying (Knuth,
//! TAOCP vol. 2, 4.5.1).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use crate::bigint::{BigInt, gcd_u128, ldexp};
use crate::error::{Error, Result};

/// An exact rational number in lowest terms.
///
/// ```
/// use chronograph_core::Rational;
///
/// let third: Rational = "1/3".parse()?;
/// let sum = &third + &Rational::from(2);
/// assert_eq!(sum.to_string(), "7/3");
/// assert_eq!(&sum * &Rational::from(3), Rational::from(7));
/// assert_eq!(Rational::from_f64(0.75), Some("3/4".parse()?));
/// assert_eq!(Rational::new(6, -4)?, "-3/2".parse()?);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Rational {
    num: BigInt,
    den: BigInt,
}

impl Rational {
    /// Zero.
    pub const fn zero() -> Self {
        Rational {
            num: BigInt::zero(),
            den: BigInt::one(),
        }
    }

    /// One.
    pub const fn one() -> Self {
        Rational {
            num: BigInt::one(),
            den: BigInt::one(),
        }
    }

    /// `numerator / denominator` in lowest terms; [`Error::InvalidArgument`] for a zero
    /// denominator.
    pub fn new(numerator: impl Into<BigInt>, denominator: impl Into<BigInt>) -> Result<Self> {
        let (num, den) = (numerator.into(), denominator.into());
        if den.is_zero() {
            return Err(Error::InvalidArgument(
                "a rational number needs a nonzero denominator".into(),
            ));
        }
        Ok(Self::reduce(num, den))
    }

    /// The integer `value`.
    pub fn from_integer(value: BigInt) -> Self {
        Rational {
            num: value,
            den: BigInt::one(),
        }
    }

    /// `num / den` in lowest terms (`den != 0`).
    fn reduce(num: BigInt, den: BigInt) -> Self {
        let (num, den) = if den.is_negative() {
            (-num, -den)
        } else {
            (num, den)
        };
        if num.is_zero() {
            return Self::zero();
        }
        let g = num.gcd(&den);
        if g.is_one() {
            Rational { num, den }
        } else {
            Rational {
                num: num.div_exact(&g),
                den: den.div_exact(&g),
            }
        }
    }

    /// From a numerator and a positive denominator that fit 128 bits, reducing them.
    fn reduce_i128(num: i128, den: i128) -> Self {
        debug_assert!(den > 0);
        if num == 0 {
            return Self::zero();
        }
        if den == 1 {
            return Self::from_integer(BigInt::from(num));
        }
        let g = gcd_u128(num.unsigned_abs(), den as u128) as i128;
        Rational {
            num: BigInt::from(num / g),
            den: BigInt::from(den / g),
        }
    }

    /// The numerator (its sign is the number's).
    pub fn numer(&self) -> &BigInt {
        &self.num
    }

    /// The denominator, positive.
    pub fn denom(&self) -> &BigInt {
        &self.den
    }

    /// Whether the value is zero.
    pub fn is_zero(&self) -> bool {
        self.num.is_zero()
    }

    /// Whether the value is an integer.
    pub fn is_integer(&self) -> bool {
        self.den.is_one()
    }

    /// Whether the value is negative.
    pub fn is_negative(&self) -> bool {
        self.num.is_negative()
    }

    /// Whether the value is positive.
    pub fn is_positive(&self) -> bool {
        self.num.signum() == Ordering::Greater
    }

    /// The sign as an ordering against zero.
    pub fn signum(&self) -> Ordering {
        self.num.signum()
    }

    /// The absolute value.
    pub fn abs(&self) -> Rational {
        Rational {
            num: self.num.abs(),
            den: self.den.clone(),
        }
    }

    /// `1 / self`, or `None` for zero.
    pub fn recip(&self) -> Option<Rational> {
        if self.is_zero() {
            return None;
        }
        Some(if self.num.is_negative() {
            Rational {
                num: -&self.den,
                den: -&self.num,
            }
        } else {
            Rational {
                num: self.den.clone(),
                den: self.num.clone(),
            }
        })
    }

    /// `self / other`, or `None` if `other` is zero.
    pub fn checked_div(&self, other: &Rational) -> Option<Rational> {
        other.recip().map(|r| self * &r)
    }

    /// `self · multiple` for a multiple of the denominator.
    pub(crate) fn times(&self, multiple: &BigInt) -> Cow<'_, BigInt> {
        if self.den == *multiple || self.is_zero() {
            Cow::Borrowed(&self.num)
        } else {
            Cow::Owned(&self.num * &multiple.div_exact(&self.den))
        }
    }

    fn small(&self) -> Option<(i64, i64)> {
        Some((self.num.to_i64()?, self.den.to_i64()?))
    }

    /// The exact value of a finite `f64`; `None` for NaN and infinities.
    pub fn from_f64(x: f64) -> Option<Rational> {
        if !x.is_finite() {
            return None;
        }
        if x == 0.0 {
            return Some(Rational::zero());
        }
        let bits = x.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i64;
        let fraction = bits & ((1u64 << 52) - 1);
        // x = ±mantissa · 2^power
        let (mantissa, power) = if exponent == 0 {
            (fraction, -1074)
        } else {
            (fraction | 1 << 52, exponent - 1075)
        };
        let zeros = mantissa.trailing_zeros() as i64;
        let (mantissa, power) = (mantissa >> zeros, power + zeros);
        let m = BigInt::from(mantissa);
        let m = if x < 0.0 { -m } else { m };
        Some(if power >= 0 {
            Rational::from_integer(m.shl(power as u64))
        } else {
            Rational {
                num: m,
                den: BigInt::one().shl((-power) as u64),
            }
        })
    }

    /// The nearest `f64` (ties to even), as Python's `float(Fraction)`; infinite beyond the
    /// `f64` range.
    pub fn to_f64(&self) -> f64 {
        if self.den.is_one() {
            return self.num.to_f64();
        }
        if let Some((n, d)) = self.small() {
            // Both exact in f64, so one rounding: the correctly rounded quotient.
            if n.unsigned_abs() < 1 << 53 && d < 1 << 53 {
                return n as f64 / d as f64;
            }
        }
        let negative = self.num.is_negative();
        let p = self.num.abs();
        let q = &self.den;
        // 2^lg <= p/q < 2^(lg+1)
        let mut lg = p.bits() as i64 - q.bits() as i64;
        if lg >= 0 {
            if p < q.shl(lg as u64) {
                lg -= 1;
            }
        } else if p.shl((-lg) as u64) < *q {
            lg -= 1;
        }
        if lg > 1023 {
            return if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        // Round p/q to an integer multiple of 2^e: 53 significant bits, fewer when subnormal.
        let e = (lg - 52).max(-1074);
        let (n, d) = if e >= 0 {
            (p, q.shl(e as u64))
        } else {
            (p.shl((-e) as u64), q.clone())
        };
        let (quotient, remainder) = n.div_rem(&d).expect("positive denominator");
        let twice = remainder.shl(1);
        let up = match twice.cmp(&d) {
            Ordering::Greater => true,
            Ordering::Equal => !quotient.is_even(),
            Ordering::Less => false,
        };
        let quotient = if up {
            &quotient + &BigInt::one()
        } else {
            quotient
        };
        // At most 2^53: exact as an f64, and scaling by a power of two is exact.
        let x = ldexp(quotient.to_f64(), e);
        if negative { -x } else { x }
    }
}

impl Default for Rational {
    fn default() -> Self {
        Rational::zero()
    }
}

impl From<BigInt> for Rational {
    fn from(value: BigInt) -> Self {
        Rational::from_integer(value)
    }
}

macro_rules! from_int {
    ($($t:ty),*) => {$(
        impl From<$t> for Rational {
            fn from(value: $t) -> Self {
                Rational::from_integer(BigInt::from(value))
            }
        }
    )*};
}
from_int!(i8, i16, i32, i64, i128, u8, u16, u32, u64, u128, usize);

impl std::ops::Add<&Rational> for &Rational {
    type Output = Rational;
    fn add(self, other: &Rational) -> Rational {
        if self.is_zero() {
            return other.clone();
        }
        if other.is_zero() {
            return self.clone();
        }
        if let (Some((a, b)), Some((c, d))) = (self.small(), other.small()) {
            let (a, b, c, d) = (a as i128, b as i128, c as i128, d as i128);
            if b == d {
                return Rational::reduce_i128(a + c, b);
            }
            let g = gcd_u128(b as u128, d as u128) as i128;
            let (b1, d1) = (b / g, d / g);
            // |a d1 + c b1| < 2^127 and b1 d < 2^126.
            return Rational::reduce_i128(a * d1 + c * b1, b1 * d);
        }
        if self.den == other.den {
            return Rational::reduce(&self.num + &other.num, self.den.clone());
        }
        let g = self.den.gcd(&other.den);
        if g.is_one() {
            let num = &(&self.num * &other.den) + &(&other.num * &self.den);
            return Rational {
                num,
                den: &self.den * &other.den,
            }
            .normalized_zero();
        }
        let b1 = self.den.div_exact(&g);
        let d1 = other.den.div_exact(&g);
        let num = &(&self.num * &d1) + &(&other.num * &b1);
        // gcd(num, b1 d1 g) = gcd(num, g) because gcd(num, b1) = gcd(num, d1) = 1.
        let g2 = num.gcd(&g);
        if num.is_zero() {
            return Rational::zero();
        }
        Rational {
            num: num.div_exact(&g2),
            den: &b1 * &other.den.div_exact(&g2),
        }
    }
}

impl Rational {
    fn normalized_zero(self) -> Rational {
        if self.num.is_zero() {
            Rational::zero()
        } else {
            self
        }
    }
}

impl std::ops::Neg for &Rational {
    type Output = Rational;
    fn neg(self) -> Rational {
        Rational {
            num: -&self.num,
            den: self.den.clone(),
        }
    }
}

impl std::ops::Neg for Rational {
    type Output = Rational;
    fn neg(self) -> Rational {
        Rational {
            num: -self.num,
            den: self.den,
        }
    }
}

impl std::ops::Sub<&Rational> for &Rational {
    type Output = Rational;
    fn sub(self, other: &Rational) -> Rational {
        if let (Some((a, b)), Some((c, d))) = (self.small(), other.small()) {
            let (a, b, c, d) = (a as i128, b as i128, c as i128, d as i128);
            if b == d {
                return Rational::reduce_i128(a - c, b);
            }
            let g = gcd_u128(b as u128, d as u128) as i128;
            let (b1, d1) = (b / g, d / g);
            return Rational::reduce_i128(a * d1 - c * b1, b1 * d);
        }
        self + &(-other)
    }
}

impl std::ops::Mul<&Rational> for &Rational {
    type Output = Rational;
    fn mul(self, other: &Rational) -> Rational {
        if self.is_zero() || other.is_zero() {
            return Rational::zero();
        }
        if let (Some((a, b)), Some((c, d))) = (self.small(), other.small()) {
            let (a, b, c, d) = (a as i128, b as i128, c as i128, d as i128);
            if b == 1 && d == 1 {
                return Rational::from_integer(BigInt::from(a * c));
            }
            let g1 = gcd_u128(a.unsigned_abs(), d as u128) as i128;
            let g2 = gcd_u128(c.unsigned_abs(), b as u128) as i128;
            return Rational {
                num: BigInt::from((a / g1) * (c / g2)),
                den: BigInt::from((b / g2) * (d / g1)),
            };
        }
        let g1 = self.num.gcd(&other.den);
        let g2 = other.num.gcd(&self.den);
        Rational {
            num: &self.num.div_exact(&g1) * &other.num.div_exact(&g2),
            den: &self.den.div_exact(&g2) * &other.den.div_exact(&g1),
        }
    }
}

impl std::ops::Div<&Rational> for &Rational {
    type Output = Rational;
    /// Panics on division by zero, like integer division; see [`Rational::checked_div`].
    fn div(self, other: &Rational) -> Rational {
        self.checked_div(other).expect("division by zero")
    }
}

macro_rules! owned_ops {
    ($($trait:ident $method:ident),*) => {$(
        impl std::ops::$trait<Rational> for Rational {
            type Output = Rational;
            fn $method(self, other: Rational) -> Rational {
                std::ops::$trait::$method(&self, &other)
            }
        }
        impl std::ops::$trait<&Rational> for Rational {
            type Output = Rational;
            fn $method(self, other: &Rational) -> Rational {
                std::ops::$trait::$method(&self, other)
            }
        }
    )*};
}
owned_ops!(Add add, Sub sub, Mul mul, Div div);

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        if let (Some((a, b)), Some((c, d))) = (self.small(), other.small()) {
            return (a as i128 * d as i128).cmp(&(c as i128 * b as i128));
        }
        let (sa, sb) = (self.signum(), other.signum());
        if sa != sb {
            return sa.cmp(&sb);
        }
        if self.den == other.den {
            return self.num.cmp(&other.num);
        }
        (&self.num * &other.den).cmp(&(&other.num * &self.den))
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Rational {
    /// `p/q`, or `p` for an integer (as Python's `str(Fraction)`). Numeric padding
    /// applies to the whole fraction.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den.is_one() {
            fmt::Display::fmt(&self.num, f)
        } else if f.width().is_some() || f.sign_plus() {
            let text = format!("{}/{}", self.num, self.den);
            f.pad_integral(!self.is_negative(), "", text.trim_start_matches('-'))
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

impl fmt::Debug for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Rational {
    type Err = Error;

    /// Parses `p` or `p/q`: decimal integers with an optional sign on `p`, and `q` nonzero
    /// (unsigned).
    fn from_str(s: &str) -> Result<Self> {
        let invalid = || Error::InvalidArgument(format!("invalid rational number {s:?}"));
        match s.split_once('/') {
            None => Ok(Rational::from_integer(s.parse().map_err(|_| invalid())?)),
            Some((p, q)) => {
                if q.starts_with(['+', '-']) {
                    return Err(invalid());
                }
                let num: BigInt = p.parse().map_err(|_| invalid())?;
                let den: BigInt = q.parse().map_err(|_| invalid())?;
                Rational::new(num, den).map_err(|_| invalid())
            }
        }
    }
}

/// Numbers with a common denominator, which is positive.
#[derive(Clone, Debug)]
pub(crate) struct Fractions {
    pub(crate) numerators: Vec<BigInt>,
    pub(crate) denominator: BigInt,
}

impl Fractions {
    /// The numbers over their least common denominator.
    pub(crate) fn new<'a>(numbers: impl Iterator<Item = &'a Rational> + Clone) -> Self {
        let denominator = numbers
            .clone()
            .fold(BigInt::one(), |common, x| common.lcm(&x.den));
        Fractions {
            numerators: numbers
                .map(|x| x.times(&denominator).into_owned())
                .collect(),
            denominator,
        }
    }
}

/// A sum of products of numbers with integers, for example with the numerators of [`Fractions`]. It
/// takes one gcd at the end instead of several for every term.
#[derive(Clone, Debug)]
pub(crate) struct Sum {
    numerator: BigInt,
    /// A common multiple of the denominators so far.
    denominator: BigInt,
}

impl Sum {
    pub(crate) const fn new() -> Self {
        Sum {
            numerator: BigInt::zero(),
            denominator: BigInt::one(),
        }
    }

    /// Adds `a n`.
    pub(crate) fn add(&mut self, a: &Rational, n: &BigInt) {
        if n.is_zero() {
            return;
        }
        if !a.is_integer() && a.den != self.denominator {
            let common = self.denominator.clone().lcm(&a.den);
            self.numerator = &self.numerator * &common.div_exact(&self.denominator);
            self.denominator = common;
        }
        self.numerator = &self.numerator + &(&*a.times(&self.denominator) * n);
    }

    pub(crate) fn total(self) -> Rational {
        Rational::reduce(self.numerator, self.denominator)
    }
}

impl<'a> FromIterator<(&'a Rational, &'a BigInt)> for Sum {
    fn from_iter<I: IntoIterator<Item = (&'a Rational, &'a BigInt)>>(terms: I) -> Self {
        let mut sum = Sum::new();
        terms.into_iter().for_each(|(a, n)| sum.add(a, n));
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;

    fn q(s: &str) -> Rational {
        s.parse().unwrap()
    }

    /// An independent model: numerator and denominator as i128, reduced by Euclid's algorithm.
    fn model(n: i128, d: i128) -> (i128, i128) {
        let (mut a, mut b) = (n.abs(), d.abs());
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let s = if d < 0 { -1 } else { 1 };
        (s * n / a, s * d / a)
    }

    #[test]
    fn display_respects_numeric_formatting() {
        let n = 5_i128;
        let x = Rational::from(BigInt::from(n));
        assert_eq!(
            format!("{x:>25} {x:+} {x:08}"),
            format!("{n:>25} {n:+} {n:08}")
        );
        assert_eq!(format!("{:>8}", q("5/2")), "     5/2");
        assert_eq!(format!("{:+08}", q("5/2")), "+00005/2");
        assert_eq!(format!("{:08}", q("-5/2")), "-00005/2");
    }

    #[test]
    fn small_arithmetic_matches_an_i128_model() {
        let mut r = Rng::new(3);
        let mut values = Vec::new();
        for _ in 0..120 {
            let n = r.below(2001) as i128 - 1000;
            let d = r.below(999) as i128 + 1;
            values.push((n, d));
        }
        values.push((i64::MAX as i128, 1));
        values.push((i64::MIN as i128 + 1, i64::MAX as i128));
        for &(a, b) in &values {
            let x = Rational::new(a as i64, b as i64).unwrap();
            assert_eq!((x.numer().to_i128(), x.denom().to_i128()), {
                let (n, d) = model(a, b);
                (Some(n), Some(d))
            });
            for &(c, d) in values.iter().step_by(5) {
                let y = Rational::new(c as i64, d as i64).unwrap();
                let check = |got: Rational, n: i128, dd: i128| {
                    let (n, dd) = model(n, dd);
                    assert_eq!(
                        (got.numer().to_i128(), got.denom().to_i128()),
                        (Some(n), Some(dd))
                    );
                };
                check(&x + &y, a * d + c * b, b * d);
                check(&x - &y, a * d - c * b, b * d);
                check(&x * &y, a * c, b * d);
                if c != 0 {
                    check(&x / &y, a * d, b * c);
                }
                assert_eq!(x.cmp(&y), (a * d).cmp(&(c * b)));
            }
        }
    }

    #[test]
    fn large_arithmetic_is_consistent() {
        let big = q("123456789012345678901234567890/98765432109876543210987654321");
        let other = q("-5/340282366920938463463374607431768211457");
        let sum = &big + &other;
        assert_eq!(&sum - &other, big);
        assert_eq!(&(&big * &other) / &other, big);
        assert!(other < Rational::zero() && big > other);
        assert_eq!((&big - &big), Rational::zero());
        assert_eq!(big.recip().unwrap().recip().unwrap(), big);
        assert_eq!(&big * &big.recip().unwrap(), Rational::one());
        let third = q("1/3");
        let mut acc = Rational::zero();
        for _ in 0..3 {
            acc = &acc + &third;
        }
        assert_eq!(acc, Rational::one());
        assert!(Rational::zero().recip().is_none());
    }

    #[test]
    fn scalar_products_over_one_denominator() {
        let long = "123456789012345678901234567890/98765432109876543210987654321";
        let v = ["1/2", "0", "-1/3", "5", "1/2", long].map(q);
        let a = ["3", "1/7", "-2/9", "0", "1/2", "-4"].map(q);
        let over = Fractions::new(v.iter());
        for (v, n) in v.iter().zip(&over.numerators) {
            assert_eq!(
                Rational::new(n.clone(), over.denominator.clone()),
                Ok(v.clone())
            );
        }
        let product = a.iter().zip(&over.numerators).collect::<Sum>().total();
        let expected = a
            .iter()
            .zip(&v)
            .fold(Rational::zero(), |s, (a, v)| &s + &(a * v));
        assert_eq!(&product / &Rational::from(over.denominator), expected);
        assert_eq!(
            Fractions::new([q("1/6"), q("3/4")].iter()).denominator,
            12.into()
        );
    }

    #[test]
    fn parsing_formatting_and_floats() {
        assert_eq!(q("-6/4").to_string(), "-3/2");
        assert_eq!(q("+7").to_string(), "7");
        assert_eq!(q("0/5"), Rational::zero());
        for bad in ["", "1/", "/2", "1/0", "1/-2", "1.5", "a/b", "1//2", "1/2/3"] {
            assert!(bad.parse::<Rational>().is_err(), "{bad:?}");
        }
        for x in [
            0.1,
            -2.5,
            1e300,
            5e-324,
            f64::MAX,
            f64::MIN_POSITIVE,
            3.0,
            -0.0,
        ] {
            let exact = Rational::from_f64(x).unwrap();
            assert_eq!(exact.to_f64(), x, "{x}");
        }
        assert_eq!(
            Rational::from_f64(0.1).unwrap().to_string(),
            "3602879701896397/36028797018963968"
        );
        assert!(Rational::from_f64(f64::NAN).is_none());
        assert_eq!(q("1/3").to_f64(), 1.0 / 3.0);
        // Halfway between the two doubles nearest 1 + 2^-52 · (1/2): ties to even.
        let half_ulp = q("9007199254740993/9007199254740992"); // 1 + 2^-53
        assert_eq!(half_ulp.to_f64(), 1.0);
        let up = &half_ulp + &q("1/340282366920938463463374607431768211456");
        assert_eq!(up.to_f64(), 1.0 + f64::EPSILON);
        // Subnormal results round once.
        let tiny = Rational::new(3, BigInt::one().shl(1076)).unwrap(); // 0.75 · 2^-1074
        assert_eq!(tiny.to_f64(), f64::from_bits(1));
        let tie = Rational::new(1, BigInt::one().shl(1075)).unwrap(); // 0.5 · 2^-1074
        assert_eq!(tie.to_f64(), 0.0);
        let huge = Rational::from_integer(BigInt::one().shl(1024));
        assert_eq!(huge.to_f64(), f64::INFINITY);
        assert_eq!((-huge).to_f64(), f64::NEG_INFINITY);
    }
}
