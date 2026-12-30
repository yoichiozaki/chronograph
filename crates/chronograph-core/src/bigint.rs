//! Arbitrary-precision signed integers for exact arithmetic (see [`crate::Rational`]).
//!
//! Values that fit an `i64` are stored inline; larger ones as a sign and a magnitude of 32-bit
//! limbs (least significant first). The representation is canonical (every value has exactly
//! one), so equality and hashing are structural. Multiplication is schoolbook, division is
//! Knuth's algorithm D (TAOCP vol. 2, 4.3.1) and the greatest common divisor is Lehmer's variant
//! of Euclid's algorithm, which finishes with Stein's binary algorithm once both operands fit 128
//! bits.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use crate::cancel::{poll, poll_by};
use crate::error::{Error, Result};

/// An arbitrary-precision signed integer.
///
/// ```
/// use chronograph_core::BigInt;
///
/// let a: BigInt = "123456789012345678901234567890".parse()?;
/// let b = BigInt::from(987654321u64);
/// let (q, r) = a.div_rem(&b).unwrap();
/// assert_eq!(&(&q * &b) + &r, a);
/// assert_eq!(q.to_string(), "124999998873437499901");
/// assert_eq!(BigInt::from(-12).gcd(&BigInt::from(18)), BigInt::from(6));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BigInt(Repr);

#[derive(Clone, PartialEq, Eq, Hash)]
enum Repr {
    /// Every value in the `i64` range.
    Small(i64),
    /// A value outside the `i64` range: its sign and its magnitude (no zero top limb).
    Large { neg: bool, mag: Vec<u32> },
}

/// The magnitude of an `i64` as at most two limbs on the stack.
struct SmallMag {
    limbs: [u32; 2],
    len: usize,
}

impl SmallMag {
    fn new(x: i64) -> Self {
        let m = x.unsigned_abs();
        let limbs = [m as u32, (m >> 32) as u32];
        let len = if m == 0 {
            0
        } else if m >> 32 == 0 {
            1
        } else {
            2
        };
        SmallMag { limbs, len }
    }

    fn as_slice(&self) -> &[u32] {
        &self.limbs[..self.len]
    }
}

impl BigInt {
    /// Zero.
    pub const fn zero() -> Self {
        BigInt(Repr::Small(0))
    }

    /// One.
    pub const fn one() -> Self {
        BigInt(Repr::Small(1))
    }

    /// The canonical value with sign `neg` and magnitude `mag` (limbs, least significant
    /// first; trailing zero limbs allowed).
    fn from_parts(neg: bool, mut mag: Vec<u32>) -> Self {
        while mag.last() == Some(&0) {
            mag.pop();
        }
        if mag.len() <= 2 {
            let m = mag.first().copied().unwrap_or(0) as u64
                | (mag.get(1).copied().unwrap_or(0) as u64) << 32;
            if !neg && m <= i64::MAX as u64 {
                return BigInt(Repr::Small(m as i64));
            }
            if neg && m <= 1u64 << 63 {
                return BigInt(Repr::Small((m as i64).wrapping_neg()));
            }
        }
        BigInt(Repr::Large { neg, mag })
    }

    fn from_u128_parts(neg: bool, m: u128) -> Self {
        let mag = vec![
            m as u32,
            (m >> 32) as u32,
            (m >> 64) as u32,
            (m >> 96) as u32,
        ];
        Self::from_parts(neg, mag)
    }

    /// The number whose digits in `base`, below `2^62`, are given from the highest to the lowest; they
    /// may be negative, but at most half the base.
    pub(crate) fn from_digits(digits: impl Iterator<Item = i64>, base: u64) -> Self {
        let mut neg = false;
        let mut limbs: Vec<u64> = Vec::new();
        for d in digits {
            if limbs.is_empty() {
                if d != 0 {
                    neg = d < 0;
                    limbs.push(d.unsigned_abs());
                }
                continue;
            }
            // The sum is positive: the limbs times the base are more than any digit.
            let mut carry = i128::from(if neg { -d } else { d });
            for limb in &mut limbs {
                let t = (u128::from(*limb) * u128::from(base)) as i128 + carry;
                *limb = t as u64;
                carry = t >> 64;
            }
            if carry != 0 {
                limbs.push(carry as u64);
            }
        }
        let mag = limbs
            .iter()
            .flat_map(|&l| [l as u32, (l >> 32) as u32])
            .collect();
        Self::from_parts(neg, mag)
    }

    /// Calls `f(negative, magnitude)` without allocating for inline values.
    fn with_mag<R>(&self, f: impl FnOnce(bool, &[u32]) -> R) -> R {
        match &self.0 {
            Repr::Small(x) => f(*x < 0, SmallMag::new(*x).as_slice()),
            Repr::Large { neg, mag } => f(*neg, mag),
        }
    }

    /// Whether the value is zero.
    pub fn is_zero(&self) -> bool {
        matches!(self.0, Repr::Small(0))
    }

    /// Whether the value is one.
    pub fn is_one(&self) -> bool {
        matches!(self.0, Repr::Small(1))
    }

    /// Whether the value is negative.
    pub fn is_negative(&self) -> bool {
        match &self.0 {
            Repr::Small(x) => *x < 0,
            Repr::Large { neg, .. } => *neg,
        }
    }

    /// The sign: `Less` for negative values, `Equal` for zero, `Greater` for positive ones.
    pub fn signum(&self) -> Ordering {
        match &self.0 {
            Repr::Small(x) => x.cmp(&0),
            Repr::Large { neg: true, .. } => Ordering::Less,
            Repr::Large { neg: false, .. } => Ordering::Greater,
        }
    }

    /// Whether the value is even.
    pub fn is_even(&self) -> bool {
        match &self.0 {
            Repr::Small(x) => x & 1 == 0,
            Repr::Large { mag, .. } => mag[0] & 1 == 0,
        }
    }

    /// The value as an `i64`, if it fits.
    pub fn to_i64(&self) -> Option<i64> {
        match self.0 {
            Repr::Small(x) => Some(x),
            Repr::Large { .. } => None,
        }
    }

    /// The value as an `i128`, if it fits.
    pub fn to_i128(&self) -> Option<i128> {
        self.with_mag(|neg, mag| {
            let m = mag_to_u128(mag)?;
            if neg {
                if m <= 1u128 << 127 {
                    Some((m as i128).wrapping_neg())
                } else {
                    None
                }
            } else {
                i128::try_from(m).ok()
            }
        })
    }

    /// The value as a `u64`, if it fits.
    pub fn to_u64(&self) -> Option<u64> {
        self.to_u128().and_then(|m| u64::try_from(m).ok())
    }

    /// The value as a `u128`, if it fits.
    pub fn to_u128(&self) -> Option<u128> {
        self.with_mag(|neg, mag| if neg { None } else { mag_to_u128(mag) })
    }

    /// The number of bits of the magnitude (0 for zero).
    pub fn bits(&self) -> u64 {
        self.with_mag(|_, mag| mag_bits(mag))
    }

    /// The absolute value.
    pub fn abs(&self) -> BigInt {
        if self.is_negative() {
            -self
        } else {
            self.clone()
        }
    }

    /// The magnitude in little-endian bytes (no trailing zero byte; empty for zero) and whether
    /// the value is negative: the form `int.from_bytes(bytes, "little")` reads.
    pub fn to_le_bytes(&self) -> (bool, Vec<u8>) {
        self.with_mag(|neg, mag| {
            let mut bytes: Vec<u8> = mag.iter().flat_map(|l| l.to_le_bytes()).collect();
            while bytes.last() == Some(&0) {
                bytes.pop();
            }
            (neg, bytes)
        })
    }

    /// The value with sign `negative` and the magnitude given as little-endian bytes.
    pub fn from_le_bytes(negative: bool, bytes: &[u8]) -> BigInt {
        let mag = bytes
            .chunks(4)
            .map(|c| {
                let mut word = [0u8; 4];
                word[..c.len()].copy_from_slice(c);
                u32::from_le_bytes(word)
            })
            .collect();
        Self::from_parts(negative, mag)
    }

    /// Truncated division: the quotient rounded towards zero and the remainder, whose sign is
    /// the dividend's (as Rust's `/` and `%` on integers). `None` for a zero divisor.
    pub fn div_rem(&self, divisor: &BigInt) -> Option<(BigInt, BigInt)> {
        if divisor.is_zero() {
            return None;
        }
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &divisor.0) {
            let (a, b) = (i128::from(*a), i128::from(*b));
            return Some((BigInt::from(a / b), BigInt::from(a % b)));
        }
        Some(self.with_mag(|na, ma| {
            divisor.with_mag(|nb, mb| {
                let (q, r) = mag_div_rem(ma, mb);
                (Self::from_parts(na != nb, q), Self::from_parts(na, r))
            })
        }))
    }

    /// The quotient of a division known to be exact (`self` a multiple of `divisor`).
    pub(crate) fn div_exact(&self, divisor: &BigInt) -> BigInt {
        if divisor.is_one() {
            return self.clone();
        }
        let (q, r) = self.div_rem(divisor).expect("nonzero divisor");
        debug_assert!(r.is_zero(), "inexact division");
        q
    }

    /// The greatest common divisor, nonnegative (`gcd(0, 0) = 0`).
    pub fn gcd(&self, other: &BigInt) -> BigInt {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &other.0) {
            return BigInt::from(gcd_u64(a.unsigned_abs(), b.unsigned_abs()));
        }
        if self.is_one() || other.is_one() {
            return Self::one();
        }
        self.with_mag(|_, a| other.with_mag(|_, b| Self::from_parts(false, mag_gcd(a, b))))
    }

    /// The least common multiple of two positive numbers.
    pub(crate) fn lcm(self, other: &BigInt) -> BigInt {
        if other.is_one() || self == *other {
            return self;
        }
        // Often this one is a multiple of the other, and a division takes less time than a gcd.
        let (_, rest) = self.div_rem(other).expect("a positive number");
        if rest.is_zero() {
            return self;
        }
        &self.div_exact(&self.gcd(other)) * other
    }

    /// `self · 2^bits`.
    pub(crate) fn shl(&self, bits: u64) -> BigInt {
        if bits == 0 || self.is_zero() {
            return self.clone();
        }
        self.with_mag(|neg, mag| Self::from_parts(neg, mag_shl(mag, bits)))
    }

    /// The nearest `f64` (ties to even); infinite beyond the `f64` range.
    pub fn to_f64(&self) -> f64 {
        match &self.0 {
            // `as` rounds to nearest, ties to even.
            Repr::Small(x) => *x as f64,
            Repr::Large { neg, mag } => {
                let bits = mag_bits(mag);
                // The top 64 bits, with every lower bit folded into bit 0 (sticky), round like
                // the whole magnitude because 64 > 53 + 2.
                let shift = bits - 64;
                let top = mag_shr(mag, shift);
                let mut word = mag_to_u128(&top).unwrap_or(0) as u64;
                if mag_has_low_bits(mag, shift) {
                    word |= 1;
                }
                let x = ldexp(word as f64, shift as i64);
                if *neg { -x } else { x }
            }
        }
    }
}

/// `x · 2^e` for an `x` without rounding error in the result unless it overflows (then it is
/// infinite) or `e` is below the subnormal range (callers keep `e >= -1074`).
pub(crate) fn ldexp(mut x: f64, mut e: i64) -> f64 {
    while e > 1023 {
        x *= f64::from_bits(2046u64 << 52); // 2^1023
        e -= 1023;
        if x.is_infinite() {
            return x;
        }
    }
    while e < -1022 {
        let step = (-1022 - e).min(52);
        x *= f64::from_bits(((1023 - step) as u64) << 52);
        e += step;
    }
    x * f64::from_bits(((e + 1023) as u64) << 52)
}

/// `n / d` for `d != 0` to nearly all digits of an `f64`, whatever the lengths of the two are; infinite
/// or zero beyond the `f64` range.
pub(crate) fn ratio_to_f64(n: &BigInt, d: &BigInt) -> f64 {
    // The top 64 bits, and how many follow.
    let leading = |x: &BigInt| {
        let shift = x.bits().saturating_sub(64);
        let top = x.with_mag(|_, mag| mag_to_u128(&mag_shr(mag, shift)));
        (top.unwrap_or(0) as f64, shift as i64)
    };
    let ((a, i), (b, j)) = (leading(n), leading(d));
    let x = ldexp(a / b, i - j);
    if n.is_negative() == d.is_negative() {
        x
    } else {
        -x
    }
}

// ---------------------------------------------------------------------------------------------
// Magnitudes: little-endian `u32` limbs, possibly with trailing zeros on input, normalized on
// output.

/// Polls for `steps` steps on limbs, if those are many.
#[inline]
fn poll_limbs(steps: usize) {
    if steps >= 64 {
        poll_by(steps / 64);
    }
}

/// Loops over at least so many limbs poll in between, too.
const MANY: usize = 1024;

fn trim(mut v: Vec<u32>) -> Vec<u32> {
    while v.last() == Some(&0) {
        v.pop();
    }
    v
}

fn mag_len(a: &[u32]) -> usize {
    a.iter().rposition(|&l| l != 0).map_or(0, |i| i + 1)
}

fn mag_to_u128(a: &[u32]) -> Option<u128> {
    let a = &a[..mag_len(a)];
    if a.len() > 4 {
        return None;
    }
    Some(
        a.iter()
            .enumerate()
            .fold(0u128, |acc, (i, &l)| acc | (l as u128) << (32 * i)),
    )
}

fn mag_bits(a: &[u32]) -> u64 {
    let n = mag_len(a);
    if n == 0 {
        0
    } else {
        32 * n as u64 - u64::from(a[n - 1].leading_zeros())
    }
}

fn mag_cmp(a: &[u32], b: &[u32]) -> Ordering {
    let (a, b) = (&a[..mag_len(a)], &b[..mag_len(b)]);
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn mag_add(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for (i, &x) in long.iter().enumerate() {
        let s = x as u64 + short.get(i).copied().unwrap_or(0) as u64 + carry;
        out.push(s as u32);
        carry = s >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    out
}

/// `a - b` for `a >= b`.
fn mag_sub(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (i, &x) in a.iter().enumerate() {
        let mut d = x as i64 - b.get(i).copied().unwrap_or(0) as i64 - borrow;
        borrow = 0;
        if d < 0 {
            d += 1 << 32;
            borrow = 1;
        }
        out.push(d as u32);
    }
    debug_assert_eq!(borrow, 0);
    trim(out)
}

fn mag_mul(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (a, b) = (&a[..mag_len(a)], &b[..mag_len(b)]);
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    poll_limbs(a.len() * b.len());
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        if x == 0 {
            continue;
        }
        if b.len() >= MANY {
            poll();
        }
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = x as u64 * y as u64 + out[i + j] as u64 + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + b.len();
        while carry != 0 {
            let t = out[k] as u64 + carry;
            out[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    trim(out)
}

fn mag_shl(a: &[u32], bits: u64) -> Vec<u32> {
    let (words, rest) = ((bits / 32) as usize, (bits % 32) as u32);
    let mut out = vec![0u32; words];
    if rest == 0 {
        out.extend_from_slice(a);
    } else {
        let mut carry = 0u32;
        for &x in a {
            out.push(x << rest | carry);
            carry = x >> (32 - rest);
        }
        out.push(carry);
    }
    trim(out)
}

fn mag_shr(a: &[u32], bits: u64) -> Vec<u32> {
    let (words, rest) = ((bits / 32) as usize, (bits % 32) as u32);
    if words >= a.len() {
        return Vec::new();
    }
    let a = &a[words..];
    if rest == 0 {
        return trim(a.to_vec());
    }
    let mut out = Vec::with_capacity(a.len());
    for (i, &x) in a.iter().enumerate() {
        let high = a.get(i + 1).map_or(0, |&h| h << (32 - rest));
        out.push(x >> rest | high);
    }
    trim(out)
}

/// Whether any of the lowest `bits` bits of `a` is set.
fn mag_has_low_bits(a: &[u32], bits: u64) -> bool {
    let (words, rest) = ((bits / 32) as usize, (bits % 32) as u32);
    a.iter().take(words).any(|&l| l != 0)
        || (rest > 0 && a.get(words).is_some_and(|&l| l & ((1u32 << rest) - 1) != 0))
}

/// Quotient and remainder of `a` by the single limb `d > 0`.
fn mag_div_small(a: &[u32], d: u32) -> (Vec<u32>, u32) {
    poll_limbs(a.len());
    let mut q = vec![0u32; a.len()];
    let mut r = 0u64;
    for i in (0..a.len()).rev() {
        let cur = r << 32 | a[i] as u64;
        q[i] = (cur / d as u64) as u32;
        r = cur % d as u64;
    }
    (trim(q), r as u32)
}

/// Quotient and remainder of `u` by `v != 0` (Knuth's algorithm D with 32-bit digits).
fn mag_div_rem(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let (u, v) = (&u[..mag_len(u)], &v[..mag_len(v)]);
    assert!(!v.is_empty(), "division by zero");
    if mag_cmp(u, v) == Ordering::Less {
        return (Vec::new(), u.to_vec());
    }
    if v.len() == 1 {
        let (q, r) = mag_div_small(u, v[0]);
        return (q, trim(vec![r]));
    }
    let n = v.len();
    let m = u.len() - n;
    poll_limbs((m + 1) * n);
    // D1: normalize so that the divisor's top limb has its high bit set.
    let s = v[n - 1].leading_zeros();
    let vn: Vec<u32> = if s == 0 {
        v.to_vec()
    } else {
        (0..n)
            .map(|i| v[i] << s | if i > 0 { v[i - 1] >> (32 - s) } else { 0 })
            .collect()
    };
    let mut un = vec![0u32; u.len() + 1];
    if s == 0 {
        un[..u.len()].copy_from_slice(u);
    } else {
        un[u.len()] = u[u.len() - 1] >> (32 - s);
        for i in (1..u.len()).rev() {
            un[i] = u[i] << s | u[i - 1] >> (32 - s);
        }
        un[0] = u[0] << s;
    }
    let b: u64 = 1 << 32;
    let mut q = vec![0u32; m + 1];
    for j in (0..=m).rev() {
        if n >= MANY {
            poll();
        }
        // D3: estimate the quotient digit from the top two limbs, then correct it.
        let num = (un[j + n] as u64) << 32 | un[j + n - 1] as u64;
        let mut qhat = num / vn[n - 1] as u64;
        let mut rhat = num % vn[n - 1] as u64;
        while qhat >= b || qhat * vn[n - 2] as u64 > (rhat << 32 | un[j + n - 2] as u64) {
            qhat -= 1;
            rhat += vn[n - 1] as u64;
            if rhat >= b {
                break;
            }
        }
        // D4: multiply and subtract.
        let mut k: i64 = 0;
        for i in 0..n {
            let p = qhat * vn[i] as u64;
            let t = un[i + j] as i64 - k - (p & 0xFFFF_FFFF) as i64;
            un[i + j] = t as u32;
            k = (p >> 32) as i64 - (t >> 32);
        }
        let t = un[j + n] as i64 - k;
        un[j + n] = t as u32;
        // D5–D6: the estimate was one too large; add the divisor back.
        if t < 0 {
            qhat -= 1;
            let mut carry = 0u64;
            for i in 0..n {
                let s = un[i + j] as u64 + vn[i] as u64 + carry;
                un[i + j] = s as u32;
                carry = s >> 32;
            }
            un[j + n] = un[j + n].wrapping_add(carry as u32);
        }
        q[j] = qhat as u32;
    }
    // D8: unnormalize the remainder.
    let r = if s == 0 {
        un[..n].to_vec()
    } else {
        (0..n).map(|i| un[i] >> s | un[i + 1] << (32 - s)).collect()
    };
    (trim(q), trim(r))
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    if a == 0 {
        return b;
    }
    if b == 0 {
        return a;
    }
    let shift = (a | b).trailing_zeros();
    a >>= a.trailing_zeros();
    loop {
        b >>= b.trailing_zeros();
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        b -= a;
        if b == 0 {
            return a << shift;
        }
    }
}

pub(crate) fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    if a == 0 {
        return b;
    }
    if b == 0 {
        return a;
    }
    if a >> 64 == 0 && b >> 64 == 0 {
        return gcd_u64(a as u64, b as u64) as u128;
    }
    let shift = (a | b).trailing_zeros();
    a >>= a.trailing_zeros();
    loop {
        b >>= b.trailing_zeros();
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        b -= a;
        if b == 0 {
            return a << shift;
        }
    }
}

/// The top 64 bits of `a` and the bits of `b` at the same places, for `a >= b` of three limbs or
/// more.
fn leading_words(a: &[u32], b: &[u32]) -> (u64, u64) {
    let n = a.len();
    let shift = a[n - 1].leading_zeros();
    let word = |v: &[u32]| {
        let limb = |i: usize| u128::from(v.get(i).copied().unwrap_or(0));
        let top = limb(n - 1) << 64 | limb(n - 2) << 32 | limb(n - 3);
        (top << shift >> 32) as u64
    };
    (word(a), word(b))
}

/// Several steps of Euclid's algorithm at once.
struct EuclidSteps {
    /// The numbers `(a, b)` become `(|p a - q b|, |r a - s b|)`, factors of at most `2^32`.
    factors: [u64; 4],
    /// Whether the first of the two differences is the positive one, `p a - q b`.
    even: bool,
}

/// The steps that the leading words of two numbers determine whatever the other digits are (Lehmer's
/// algorithm with the condition of Collins; Knuth, TAOCP vol. 2, 4.5.2, and Jebelean 1993). `None` if
/// they do not even determine the first one.
fn euclid_steps((mut a, mut b): (u64, u64)) -> Option<EuclidSteps> {
    // The last three members of the sequences of factors.
    let (mut p, mut q) = ([0, 1, 0], [0, 0, 1]);
    let mut even = false;
    while b >= q[2] && a - b >= q[1] + q[2] {
        let quotient = a / b;
        (a, b) = (b, a % b);
        p = [p[1], p[2], p[1] + quotient * p[2]];
        q = [q[1], q[2], q[1] + quotient * q[2]];
        even = !even;
    }
    (q[0] != 0).then_some(EuclidSteps {
        factors: [p[0], q[0], p[1], q[1]],
        even,
    })
}

impl EuclidSteps {
    /// Takes the steps on numbers of the same number of limbs.
    fn take(&self, a: &mut [u32], b: &mut [u32]) {
        let [p, q, r, s] = self.factors.map(i128::from);
        let ([p, q], [r, s]) = if self.even {
            ([p, -q], [-r, s])
        } else {
            ([-p, q], [r, -s])
        };
        let (mut carry_a, mut carry_b) = (0i128, 0i128);
        for (a, b) in a.iter_mut().zip(b) {
            let (x, y) = (i128::from(*a), i128::from(*b));
            carry_a += p * x + q * y;
            carry_b += r * x + s * y;
            *a = carry_a as u32;
            *b = carry_b as u32;
            carry_a >>= 32;
            carry_b >>= 32;
        }
        debug_assert_eq!((carry_a, carry_b), (0, 0));
    }
}

fn mag_gcd(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut a, mut b) = (trim(a.to_vec()), trim(b.to_vec()));
    if mag_cmp(&a, &b) == Ordering::Less {
        std::mem::swap(&mut a, &mut b);
    }
    loop {
        if b.is_empty() {
            return a;
        }
        poll_limbs(a.len());
        if let (Some(x), Some(y)) = (mag_to_u128(&a), mag_to_u128(&b)) {
            let g = gcd_u128(x, y);
            return trim(vec![
                g as u32,
                (g >> 32) as u32,
                (g >> 64) as u32,
                (g >> 96) as u32,
            ]);
        }
        if let Some(steps) = euclid_steps(leading_words(&a, &b)) {
            b.resize(a.len(), 0);
            steps.take(&mut a, &mut b);
            (a, b) = (trim(a), trim(b));
        } else {
            let r = mag_div_rem(&a, &b).1;
            a = b;
            b = r;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Signed arithmetic.

fn signed_add(na: bool, a: &[u32], nb: bool, b: &[u32]) -> BigInt {
    if na == nb {
        return BigInt::from_parts(na, mag_add(a, b));
    }
    match mag_cmp(a, b) {
        Ordering::Equal => BigInt::zero(),
        Ordering::Greater => BigInt::from_parts(na, mag_sub(a, b)),
        Ordering::Less => BigInt::from_parts(nb, mag_sub(b, a)),
    }
}

impl std::ops::Add<&BigInt> for &BigInt {
    type Output = BigInt;
    fn add(self, other: &BigInt) -> BigInt {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &other.0) {
            return BigInt::from(i128::from(*a) + i128::from(*b));
        }
        self.with_mag(|na, a| other.with_mag(|nb, b| signed_add(na, a, nb, b)))
    }
}

impl std::ops::Sub<&BigInt> for &BigInt {
    type Output = BigInt;
    fn sub(self, other: &BigInt) -> BigInt {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &other.0) {
            return BigInt::from(i128::from(*a) - i128::from(*b));
        }
        self.with_mag(|na, a| other.with_mag(|nb, b| signed_add(na, a, !nb && !b.is_empty(), b)))
    }
}

impl std::ops::Mul<&BigInt> for &BigInt {
    type Output = BigInt;
    fn mul(self, other: &BigInt) -> BigInt {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &other.0) {
            return BigInt::from(i128::from(*a) * i128::from(*b));
        }
        self.with_mag(|na, a| other.with_mag(|nb, b| BigInt::from_parts(na != nb, mag_mul(a, b))))
    }
}

impl std::ops::Neg for &BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        match &self.0 {
            Repr::Small(x) => BigInt::from(-i128::from(*x)),
            Repr::Large { neg, mag } => BigInt::from_parts(!neg, mag.clone()),
        }
    }
}

impl std::ops::Neg for BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        -&self
    }
}

macro_rules! owned_ops {
    ($($trait:ident $method:ident),*) => {$(
        impl std::ops::$trait<BigInt> for BigInt {
            type Output = BigInt;
            fn $method(self, other: BigInt) -> BigInt {
                std::ops::$trait::$method(&self, &other)
            }
        }
        impl std::ops::$trait<&BigInt> for BigInt {
            type Output = BigInt;
            fn $method(self, other: &BigInt) -> BigInt {
                std::ops::$trait::$method(&self, other)
            }
        }
    )*};
}
owned_ops!(Add add, Sub sub, Mul mul);

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (&self.0, &other.0) {
            (Repr::Small(a), Repr::Small(b)) => a.cmp(b),
            // A large value lies outside the i64 range, beyond every small one.
            (Repr::Small(_), Repr::Large { neg, .. }) => {
                if *neg {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (Repr::Large { neg, .. }, Repr::Small(_)) => {
                if *neg {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Repr::Large { neg: na, mag: a }, Repr::Large { neg: nb, mag: b }) => match (na, nb) {
                (false, true) => Ordering::Greater,
                (true, false) => Ordering::Less,
                (false, false) => mag_cmp(a, b),
                (true, true) => mag_cmp(b, a),
            },
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Default for BigInt {
    fn default() -> Self {
        BigInt::zero()
    }
}

macro_rules! from_signed {
    ($($t:ty),*) => {$(
        impl From<$t> for BigInt {
            fn from(x: $t) -> Self {
                BigInt(Repr::Small(i64::from(x)))
            }
        }
    )*};
}
from_signed!(i8, i16, i32, i64, u8, u16, u32);

impl From<u64> for BigInt {
    fn from(x: u64) -> Self {
        BigInt::from(u128::from(x))
    }
}

impl From<usize> for BigInt {
    fn from(x: usize) -> Self {
        BigInt::from(x as u128)
    }
}

impl From<u128> for BigInt {
    fn from(x: u128) -> Self {
        if x <= i64::MAX as u128 {
            BigInt(Repr::Small(x as i64))
        } else {
            BigInt::from_u128_parts(false, x)
        }
    }
}

impl From<i128> for BigInt {
    fn from(x: i128) -> Self {
        match i64::try_from(x) {
            Ok(small) => BigInt(Repr::Small(small)),
            Err(_) => BigInt::from_u128_parts(x < 0, x.unsigned_abs()),
        }
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Repr::Small(x) = self.0 {
            return fmt::Display::fmt(&x, f);
        }
        let (neg, text) = self.with_mag(|neg, mag| {
            let mut chunks = Vec::new();
            let mut rest = mag.to_vec();
            while !rest.is_empty() {
                let (q, r) = mag_div_small(&rest, 1_000_000_000);
                chunks.push(r);
                rest = q;
            }
            let mut text = String::new();
            for (i, c) in chunks.iter().rev().enumerate() {
                if i == 0 {
                    text.push_str(&c.to_string());
                } else {
                    text.push_str(&format!("{c:09}"));
                }
            }
            (neg, text)
        });
        f.pad_integral(!neg, "", &text)
    }
}

impl fmt::Debug for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for BigInt {
    type Err = Error;

    /// Parses an optional sign (`+` or `-`) followed by ASCII decimal digits.
    fn from_str(s: &str) -> Result<Self> {
        let invalid = || Error::InvalidArgument(format!("invalid integer {s:?}"));
        let (neg, digits) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        if digits.len() <= 18 {
            let x: i64 = digits.parse().map_err(|_| invalid())?;
            return Ok(BigInt::from(if neg { -x } else { x }));
        }
        let mut mag: Vec<u32> = Vec::new();
        let first = digits.len() % 9;
        let mut start = 0;
        let mut chunks = Vec::new();
        if first > 0 {
            chunks.push(&digits[..first]);
            start = first;
        }
        while start < digits.len() {
            chunks.push(&digits[start..start + 9]);
            start += 9;
        }
        for chunk in chunks {
            poll_limbs(mag.len());
            let value: u32 = chunk.parse().map_err(|_| invalid())?;
            let scale = 10u64.pow(chunk.len() as u32);
            let mut carry = value as u64;
            for limb in mag.iter_mut() {
                let t = *limb as u64 * scale + carry;
                *limb = t as u32;
                carry = t >> 32;
            }
            if carry != 0 {
                mag.push(carry as u32);
            }
        }
        Ok(BigInt::from_parts(neg, mag))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;

    fn big(s: &str) -> BigInt {
        s.parse().unwrap()
    }

    #[test]
    fn small_and_large_values_are_canonical() {
        assert_eq!(BigInt::from(i64::MIN).to_i64(), Some(i64::MIN));
        assert_eq!(
            BigInt::from(i64::MAX as u128 + 1),
            &BigInt::from(i64::MAX) + &BigInt::one()
        );
        assert!(BigInt::from(i64::MAX as u128 + 1).to_i64().is_none());
        let back = &BigInt::from(i64::MAX as u128 + 1) - &BigInt::one();
        assert_eq!(back.to_i64(), Some(i64::MAX));
        let min = &BigInt::from(i64::MIN) - &BigInt::one();
        assert_eq!(&min + &BigInt::one(), BigInt::from(i64::MIN));
        assert_eq!((-&BigInt::from(i64::MIN)).to_u64(), Some(1u64 << 63));
        assert_eq!(
            BigInt::from_le_bytes(false, &[0, 0, 0, 0, 0, 0, 0, 0, 0]),
            BigInt::zero()
        );
        assert_eq!(big("-0"), BigInt::zero());
        assert_eq!(
            big("000000000000000000000000000000000000000042"),
            BigInt::from(42)
        );
    }

    #[test]
    fn arithmetic_matches_i128_and_u128() {
        let mut r = Rng::new(17);
        let mut samples: Vec<i128> = vec![
            0,
            1,
            -1,
            i64::MAX.into(),
            i64::MIN.into(),
            i128::MAX,
            i128::MIN + 1,
        ];
        for _ in 0..400 {
            let bits = r.below(127) as u32 + 1;
            let mag = (r.next_u64() as u128) << 64 | r.next_u64() as u128;
            let x = (mag >> (128 - bits)) as i128;
            samples.push(if r.below(2) == 0 { x } else { -x });
        }
        for &a in &samples {
            let ba = BigInt::from(a);
            assert_eq!(ba.to_i128(), Some(a));
            assert_eq!(ba.to_string(), a.to_string());
            assert_eq!(big(&a.to_string()), ba);
            assert_eq!(ba.bits(), 128 - u64::from(a.unsigned_abs().leading_zeros()));
            let (neg, bytes) = ba.to_le_bytes();
            assert_eq!(BigInt::from_le_bytes(neg, &bytes), ba);
            for &b in samples.iter().step_by(7) {
                let bb = BigInt::from(b);
                if let Some(s) = a.checked_add(b) {
                    assert_eq!((&ba + &bb).to_i128(), Some(s), "{a} + {b}");
                }
                if let Some(d) = a.checked_sub(b) {
                    assert_eq!((&ba - &bb).to_i128(), Some(d), "{a} - {b}");
                }
                if let Some(p) = a.checked_mul(b) {
                    assert_eq!((&ba * &bb).to_i128(), Some(p), "{a} * {b}");
                }
                if b != 0 && !(a == i128::MIN && b == -1) {
                    let (q, rem) = ba.div_rem(&bb).unwrap();
                    assert_eq!(
                        (q.to_i128(), rem.to_i128()),
                        (Some(a / b), Some(a % b)),
                        "{a} / {b}"
                    );
                }
                assert_eq!(ba.cmp(&bb), a.cmp(&b));
                let g = gcd_u128(a.unsigned_abs(), b.unsigned_abs());
                assert_eq!(ba.gcd(&bb).to_u128(), Some(g));
            }
        }
    }

    #[test]
    fn long_division_adds_back() {
        // Operands for which the estimated quotient digit is one too large after its
        // correction loop, so step D6 must add the divisor back (found by simulating the
        // algorithm); checked against u128 division.
        for (u, v) in [
            (
                0xffff_ffff_0000_0001_0000_0000_8000_0000u128,
                0xffff_ffff_0000_0001_0000_0001u128,
            ),
            (
                0xc66f_b37d_0000_0001_8000_0000_8000_0000,
                0x8000_0000_0000_0000_ffff_ffff,
            ),
            (
                0xffff_ffff_0000_0000_ffff_ffff_8000_0000,
                0x8000_0000_0000_0000_ffff_ffff,
            ),
        ] {
            let (q, r) = BigInt::from(u).div_rem(&BigInt::from(v)).unwrap();
            assert_eq!((q.to_u128(), r.to_u128()), (Some(u / v), Some(u % v)));
        }
    }

    #[test]
    fn long_division_round_trips() {
        let mut r = Rng::new(5);
        for _ in 0..300 {
            let la = r.below(12) as usize + 1;
            let lb = r.below(la as u64 + 1) as usize + 1;
            let mut a: Vec<u32> = (0..la).map(|_| r.next_u64() as u32).collect();
            let mut b: Vec<u32> = (0..lb).map(|_| r.next_u64() as u32).collect();
            // Edge patterns for the quotient-digit correction: maximal and minimal limbs.
            if r.below(4) == 0 {
                a.iter_mut().for_each(|l| *l = u32::MAX);
            }
            if r.below(4) == 0 {
                *b.last_mut().unwrap() = 1 << 31;
                for l in b.iter_mut().rev().skip(1) {
                    *l = 0;
                }
            }
            if b.iter().all(|&l| l == 0) {
                b[0] = 1;
            }
            let x = BigInt::from_parts(r.below(2) == 0, a);
            let y = BigInt::from_parts(r.below(2) == 0, b);
            let (q, rem) = x.div_rem(&y).unwrap();
            assert_eq!(&(&q * &y) + &rem, x);
            assert!(rem.abs() < y.abs());
            assert!(rem.is_zero() || rem.is_negative() == x.is_negative());
        }
    }

    /// Euclid's algorithm, one division per step.
    fn euclid(a: &BigInt, b: &BigInt) -> BigInt {
        let (mut a, mut b) = (a.abs(), b.abs());
        while !b.is_zero() {
            (a, b) = (b.clone(), a.div_rem(&b).unwrap().1);
        }
        a
    }

    #[test]
    fn gcd_matches_euclid() {
        let mut r = Rng::new(11);
        let mut number = |limbs: u64| {
            // Limbs of all ones and zeros put the leading words at the edge of what they determine.
            let kind = r.below(4);
            let limb = |r: &mut Rng| match kind {
                0 => [0, 1, u32::MAX, 1 << 31][r.below(4) as usize],
                _ => r.next_u64() as u32,
            };
            let mag = (0..r.below(limbs) + 1).map(|_| limb(&mut r)).collect();
            BigInt::from_parts(r.below(2) == 0, mag)
        };
        for _ in 0..3000 {
            let (x, y, common) = (number(12), number(12), number(6));
            let (a, b) = (&x * &common, &y * &common);
            let g = a.gcd(&b);
            assert_eq!(g, euclid(&a, &b), "{a} {b}");
            assert_eq!(b.gcd(&a), g);
        }
        // Consecutive Fibonacci numbers: only quotients of one, the most steps.
        let (mut a, mut b) = (BigInt::one(), BigInt::one());
        for _ in 0..500 {
            (a, b) = (&a + &b, a);
        }
        assert!(a.gcd(&b).is_one());
        let common = big("340282366920938463463374607431768211507");
        assert_eq!((&a * &common).gcd(&(&b * &common)), common);
    }

    #[test]
    fn digits_in_a_large_base() {
        let mut r = Rng::new(3);
        let base = (1u64 << 62) - 57;
        for _ in 0..200 {
            let digits: Vec<i64> = (0..r.below(9))
                .map(|_| match r.below(5) {
                    0 => 0,
                    1 => -((base / 2) as i64),
                    2 => (base / 2) as i64,
                    _ => r.below(base) as i64 - (base / 2) as i64,
                })
                .collect();
            let expected = digits.iter().fold(BigInt::zero(), |s, &d| {
                &(&s * &BigInt::from(base)) + &BigInt::from(d)
            });
            let got = BigInt::from_digits(digits.iter().copied(), base);
            assert_eq!(got, expected, "{digits:?}");
        }
    }

    #[test]
    fn display_respects_numeric_formatting() {
        for n in [5_i128, -5, 1 << 64] {
            let x = BigInt::from(n);
            assert_eq!(
                format!("{x:>25} {x:+} {x:08}"),
                format!("{n:>25} {n:+} {n:08}")
            );
        }
    }

    #[test]
    fn parsing_and_formatting() {
        let s = "-1234567890123456789012345678901234567890";
        assert_eq!(big(s).to_string(), s);
        assert_eq!(format!("{:>45}", big(s)), format!("{s:>45}"));
        for bad in ["", "-", "+", "1.0", "12a", " 1", "--1", "0x10"] {
            assert!(bad.parse::<BigInt>().is_err(), "{bad:?}");
        }
        let p = big("340282366920938463463374607431768211456"); // 2^128
        assert_eq!(p.to_u128(), None);
        assert_eq!((&p - &BigInt::one()).to_u128(), Some(u128::MAX));
        assert_eq!(p.bits(), 129);
        assert_eq!(BigInt::one().shl(128), p);
    }

    #[test]
    fn ratios_of_long_numbers() {
        let mut r = Rng::new(29);
        for _ in 0..500 {
            let mut number = |bits: u64| {
                let x = BigInt::from((r.next_u64() | 1) as i64);
                x.shl(r.below(bits))
            };
            let (n, d) = (number(900), number(900));
            let expected = crate::Rational::new(n.clone(), d.clone()).unwrap().to_f64();
            let got = ratio_to_f64(&n, &d);
            assert!(
                (got - expected).abs() <= 1e-15 * expected.abs(),
                "{n} / {d}"
            );
        }
        let long = BigInt::one().shl(5000);
        assert_eq!(ratio_to_f64(&BigInt::zero(), &long), 0.0);
        assert_eq!(ratio_to_f64(&long, &BigInt::from(3)), f64::INFINITY);
        assert_eq!(ratio_to_f64(&BigInt::from(-3), &long), 0.0);
        assert_eq!(ratio_to_f64(&-&long, &long), -1.0);
    }

    #[test]
    fn conversion_to_f64_rounds_to_nearest_even() {
        assert_eq!(BigInt::one().shl(1023).to_f64(), 2f64.powi(1023));
        assert_eq!(BigInt::one().shl(1024).to_f64(), f64::INFINITY);
        assert_eq!((-BigInt::one().shl(1024)).to_f64(), f64::NEG_INFINITY);
        // 2^64 + 2^11 lies halfway between two doubles: ties to even (down).
        let half = &BigInt::one().shl(64) + &BigInt::one().shl(11);
        assert_eq!(half.to_f64(), 2f64.powi(64));
        // One unit more is above halfway: up.
        let above = &half + &BigInt::one();
        assert_eq!(above.to_f64(), 2f64.powi(64) + 2f64.powi(12));
        let big_odd = &BigInt::one().shl(200) + &BigInt::one().shl(147); // 2^200 + half an ulp
        assert_eq!(big_odd.to_f64(), 2f64.powi(200));
        let up = &big_odd + &BigInt::one();
        assert_eq!(up.to_f64(), 2f64.powi(200) + 2f64.powi(148));
    }
}
