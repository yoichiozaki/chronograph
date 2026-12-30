//! Elementary functions that give the same bits on every platform.
//!
//! IEEE 754 fixes the results of `+`, `-`, `*`, `/` and the square root. The other functions of
//! `f64` come from the platform's mathematics library, and those of Windows, Linux, macOS and
//! WebAssembly round differently in the last place. One such bit can reverse the order of two
//! nodes or change a random choice, so the algorithms use these functions instead, which are
//! made of basic operations only. Their error is below two units in the last place, that of `tan`
//! and `cot` below three.

/// `ln 2` in two parts: `HIGH` has 21 trailing zero bits, so its products with exponents are
/// exact.
const LN_2_HIGH: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
const LN_2_LOW: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);

/// `2^e` for `-1022 <= e <= 1023`.
pub(super) fn pow2(e: i64) -> f64 {
    f64::from_bits(((e + 1023) as u64) << 52)
}

/// The binary exponent `floor(log2 x)` of a finite `x > 0`.
pub(super) fn exponent(x: f64) -> i64 {
    let bits = x.to_bits();
    match ((bits >> 52) & 0x7ff) as i64 {
        0 => -1011 - i64::from((bits & ((1 << 52) - 1)).leading_zeros()),
        e => e - 1023,
    }
}

/// `x * 2^e`, exact unless the result overflows (infinite) or underflows.
pub(crate) fn times_pow2(mut x: f64, mut e: i64) -> f64 {
    while e != 0 && x != 0.0 && x.is_finite() {
        let step = e.clamp(-1000, 1000);
        x *= pow2(step);
        e -= step;
    }
    x
}

/// The dot product, as eight interleaved sums that the compiler turns into vector instructions.
pub(super) fn dot(a: &[f64], b: &[f64]) -> f64 {
    let ((a, a_rest), (b, b_rest)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    let mut sums = [0.0; 8];
    for (a, b) in a.iter().zip(b) {
        for (sum, (x, y)) in sums.iter_mut().zip(a.iter().zip(b)) {
            *sum += x * y;
        }
    }
    let rest = a_rest.iter().zip(b_rest);
    let rest = rest.fold(0.0, |sum, (x, y)| sum + x * y);
    sums.iter().fold(rest, |total, sum| total + sum)
}

/// `sqrt(a^2 + b^2)` without overflow on the way.
pub(super) fn hypot(a: f64, b: f64) -> f64 {
    let (a, b) = (a.abs(), b.abs());
    let (small, large) = if a < b { (a, b) } else { (b, a) };
    if large == 0.0 || large.is_infinite() {
        return large;
    }
    let ratio = small / large;
    large * (1.0 + ratio * ratio).sqrt()
}

/// The natural logarithm: `-inf` at 0, NaN below.
pub(crate) fn ln(x: f64) -> f64 {
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x.is_infinite() {
        return x;
    }
    // x = m * 2^e with m in [sqrt(1/2), sqrt(2)); subnormal numbers are made normal first.
    let (x, below) = if x < f64::MIN_POSITIVE {
        (times_pow2(x, 54), 54)
    } else {
        (x, 0)
    };
    let mut e = ((x.to_bits() >> 52) & 0x7ff) as i64 - 1023;
    let mut m = times_pow2(x, -e);
    if m > std::f64::consts::SQRT_2 {
        m /= 2.0;
        e += 1;
    }
    ln_near_one(m - 1.0, (e - below) as f64)
}

/// `ln(1 + x)`, also for `x` so small that `1 + x` rounds to 1.
pub(super) fn ln_1p(x: f64) -> f64 {
    if x > -0.29 && x < 0.41 {
        ln_near_one(x, 0.0)
    } else {
        ln(1.0 + x)
    }
}

/// `ln(1 + f) + e ln 2` for `1 + f` between about `sqrt(1/2)` and `sqrt(2)`.
fn ln_near_one(f: f64, e: f64) -> f64 {
    // With s = f / (2 + f), ln(1 + f) = 2 atanh(s) = 2 s + 2 s^3 / 3 + 2 s^5 / 5 + ..., where
    // 2 s = f - f^2 / 2 + s f^2 / 2 keeps the digits of f. s^2 is below 0.0295, so the first
    // term left out is below 2^-58 of the sum.
    let s = f / (2.0 + f);
    let z = s * s;
    let mut series = 0.0;
    for j in (1..=11).rev() {
        series = z * (2.0 / f64::from(2 * j + 1) + series);
    }
    let half = 0.5 * f * f;
    let correction = half - (s * (half + series) + e * LN_2_LOW);
    e * LN_2_HIGH - (correction - f)
}

/// Nearest integer, ties away from zero. Compare the exact fractional part: adding half
/// first can round the predecessor of 0.5 up to 1.
pub(crate) fn round(x: f64) -> f64 {
    let whole = x.trunc();
    if (x - whole).abs() >= 0.5 {
        whole + x.signum()
    } else {
        whole
    }
}

/// The exponential function.
pub(crate) fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    // Beyond these bounds the result is infinite or 0.
    let x = x.clamp(-1000.0, 1000.0);
    // x = k ln 2 + r with |r| <= ln 2 / 2.
    let k = round(x * std::f64::consts::LOG2_E);
    let r = (x - k * LN_2_HIGH) - k * LN_2_LOW;
    // e^r - 1 to the 13th power: the next term is below 2^-57.
    let mut series = 0.0;
    for j in (1..=13).rev() {
        series = r / f64::from(j) * (1.0 + series);
    }
    times_pow2(1.0 + series, k as i64)
}

/// The cube root.
pub(super) fn cbrt(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    // |x| = m * 2^(3 q) with m in [1, 8); subnormal numbers are made normal first.
    let (a, below) = if x.abs() < f64::MIN_POSITIVE {
        (times_pow2(x.abs(), 54), 18)
    } else {
        (x.abs(), 0)
    };
    let q = ((a.to_bits() >> 52) as i64 - 1023).div_euclid(3);
    let m = times_pow2(a, -3 * q);
    // A guess within 2%, two steps of Halley's iteration, which cubes the relative error, and
    // one of Newton's against the rounding errors.
    let mut root = 0.7625 + m * (0.26807 - 0.01467 * m);
    for _ in 0..2 {
        let cube = root * root * root;
        root *= (cube + 2.0 * m) / (2.0 * cube + m);
    }
    root += (m / (root * root) - root) / 3.0;
    times_pow2(root, q - below).copysign(x)
}

/// 64 zero bits, then the binary digits of `2 / pi`.
const TWO_OVER_PI: [u64; 20] = [
    0,
    0xa2f9_836e_4e44_1529,
    0xfc27_57d1_f534_ddc0,
    0xdb62_9599_3c43_9041,
    0xfe51_63ab_debb_c561,
    0xb724_6e3a_424d_d2e0,
    0x0649_2eea_09d1_921c,
    0xfe1d_eb1c_b129_a73e,
    0xe882_35f5_2ebb_4484,
    0xe99c_7026_b45f_7e41,
    0x3991_d639_8353_39f4,
    0x9c84_5f8b_bdf9_283b,
    0x1ff8_97ff_de05_980f,
    0xef2f_118b_5a0a_6d1f,
    0x6d36_7ecf_27cb_09b7,
    0x4f46_3f66_9e5f_ea2d,
    0x7527_bac7_ebe5_f17b,
    0x3d07_39f7_8a52_92ea,
    0x6bfb_5fb1_1f8d_5d08,
    0x5603_3046_fc7b_6bab,
];

/// Sine and cosine, NaN for an infinite angle.
pub(crate) fn sin_cos(x: f64) -> (f64, f64) {
    if !x.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    let (quadrant, r) = quarter_turns(x.abs());
    // The Taylor series of both, nested: sin r = r (1 - z/(2·3) (1 - z/(4·5) (1 - ...))) with
    // z = r^2 below 0.617, so that the first term left out is below 2^-64.
    let z = r * r;
    let (mut s, mut c) = (0.0, 0.0);
    for j in (1..=9).rev() {
        let k = f64::from(2 * j);
        s = z / (k * (k + 1.0)) * (1.0 - s);
        c = z / ((k - 1.0) * k) * (1.0 - c);
    }
    let (s, c) = (r - r * s, 1.0 - c);
    let (sin, cos) = match quadrant {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    };
    (if x.is_sign_negative() { -sin } else { sin }, cos)
}

/// The tangent.
pub(crate) fn tan(x: f64) -> f64 {
    let (sin, cos) = sin_cos(x);
    sin / cos
}

/// The cotangent, infinite at 0.
pub(crate) fn cot(x: f64) -> f64 {
    let (sin, cos) = sin_cos(x);
    cos / sin
}

/// The angle of the point `(x, y)`, in `[-pi, pi]`; that of the origin follows the signs of its
/// zeros, as in IEEE 754.
pub(crate) fn atan2(y: f64, x: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    let (a, b) = match (x.is_infinite(), y.is_infinite()) {
        (true, true) => (1.0, 1.0),
        (true, false) => (0.0, 1.0),
        _ => (y.abs(), x.abs()),
    };
    let octant = match () {
        () if a == 0.0 => Twice::from(0.0),
        () if a <= b => small_angle(a, b),
        () if b == 0.0 || a.is_infinite() => HALF_PI,
        () => HALF_PI.plus(small_angle(b, a).negated()),
    };
    let angle = if x.is_sign_negative() {
        HALF_PI.plus(HALF_PI).plus(octant.negated())
    } else {
        octant
    };
    angle.high.copysign(y)
}

/// The angle whose tangent is `small / large`, for `0 < small <= large < inf`.
fn small_angle(small: f64, large: f64) -> Twice {
    let ratio = small / large;
    if ratio < times_pow2(1.0, -27) {
        // The next term of the series, ratio^3 / 3, is below half a unit in the last place.
        return Twice::from(ratio);
    }
    // Twice half the angle, so that few terms of the series give the first eight digits.
    let mut t = ratio;
    for _ in 0..2 {
        t /= 1.0 + (1.0 + t * t).sqrt();
    }
    let z = t * t;
    let series = z * (1.0 / 3.0 - z * (1.0 / 5.0 - z * (1.0 / 7.0 - z / 9.0)));
    let guess = 4.0 * (t - t * series);
    // The rest is the angle of the point turned back by the guess.
    let e = 1023 - (large.to_bits() >> 52) as i64;
    let (y, x) = (times_pow2(small, e), times_pow2(large, e));
    let square = Twice::product(guess, guess);
    let (mut s, mut c) = (Twice::from(0.0), Twice::from(0.0));
    for j in (1..=12).rev() {
        let k = f64::from(2 * j);
        s = square.times(ONE.plus(s.negated())).over(k * (k + 1.0));
        c = square.times(ONE.plus(c.negated())).over((k - 1.0) * k);
    }
    let (s, c) = (
        ONE.plus(s.negated()).times(Twice::from(guess)),
        ONE.plus(c.negated()),
    );
    let off = (c.times(Twice::from(y))).plus(s.times(Twice::from(-x)));
    let along = c.high * x + s.high * y;
    Twice::sum(guess, off.high / along)
}

/// The arc sine, NaN outside `[-1, 1]`.
pub(crate) fn asin(x: f64) -> f64 {
    atan2(x, ((1.0 - x) * (1.0 + x)).sqrt())
}

/// The arc cosine, NaN outside `[-1, 1]`.
pub(crate) fn acos(x: f64) -> f64 {
    atan2(((1.0 - x) * (1.0 + x)).sqrt(), x)
}

/// The logarithm to base 10, exact for the powers of ten: `-inf` at 0, NaN below.
pub(crate) fn log10(x: f64) -> f64 {
    if x <= 0.0 || !x.is_finite() {
        return ln(x);
    }
    ln_twice(x).times(LOG10_E).high
}

/// `x^y` with the special cases of IEEE 754, exact where the result is a `f64`.
pub(crate) fn pow(x: f64, y: f64) -> f64 {
    if y == 0.0 || x == 1.0 {
        return 1.0;
    }
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    let whole = y.trunc() == y;
    if x < 0.0 && x.is_finite() && !whole && y.is_finite() {
        return f64::NAN;
    }
    // Every f64 from 2^53 on is even.
    let odd = whole && y.abs() < 9007199254740992.0 && y % 2.0 != 0.0;
    let size = match x.abs() {
        1.0 => 1.0,
        a if a == 0.0 || a.is_infinite() || y.is_infinite() => {
            if (a > 1.0) == (y > 0.0) {
                f64::INFINITY
            } else {
                0.0
            }
        }
        a => {
            let log = ln_twice(a);
            let estimate = log.high * y;
            if estimate.abs() > 1000.0 {
                exp(estimate)
            } else {
                exp_twice(log.times(Twice::from(y)))
            }
        }
    };
    if odd && x.is_sign_negative() {
        -size
    } else {
        size
    }
}

/// The unevaluated sum of two floats, of which `high` is the nearest `f64`: about 105 binary
/// digits. The methods lose the last few of them, and need factors below `2^996`.
#[derive(Clone, Copy)]
struct Twice {
    high: f64,
    low: f64,
}

const ONE: Twice = Twice {
    high: 1.0,
    low: 0.0,
};
const LN_2: Twice = Twice {
    high: std::f64::consts::LN_2,
    low: f64::from_bits(0x3c7a_bc9e_3b39_803f),
};
const LOG10_E: Twice = Twice {
    high: std::f64::consts::LOG10_E,
    low: f64::from_bits(0x3c69_5355_baaa_fad3),
};
const HALF_PI: Twice = Twice {
    high: std::f64::consts::FRAC_PI_2,
    low: f64::from_bits(0x3c91_a626_3314_5c07),
};

impl Twice {
    fn from(x: f64) -> Self {
        Twice { high: x, low: 0.0 }
    }

    /// `a + b` exactly (Knuth).
    fn sum(a: f64, b: f64) -> Self {
        let high = a + b;
        let part = high - a;
        Twice {
            high,
            low: (a - (high - part)) + (b - part),
        }
    }

    /// `a * b` exactly, unless the last digits underflow (Dekker).
    fn product(a: f64, b: f64) -> Self {
        let halves = |x: f64| {
            let shifted = 134217729.0 * x; // 2^27 + 1
            let upper = shifted - (shifted - x);
            (upper, x - upper)
        };
        let ((a1, a2), (b1, b2)) = (halves(a), halves(b));
        let high = a * b;
        Twice {
            high,
            low: a2 * b2 - (((high - a1 * b1) - a2 * b1) - a1 * b2),
        }
    }

    fn negated(self) -> Self {
        Twice {
            high: -self.high,
            low: -self.low,
        }
    }

    fn plus(self, other: Self) -> Self {
        let (high, low) = (
            Self::sum(self.high, other.high),
            Self::sum(self.low, other.low),
        );
        let first = Self::sum(high.high, high.low + low.high);
        Self::sum(first.high, first.low + low.low)
    }

    fn times(self, other: Self) -> Self {
        let p = Self::product(self.high, other.high);
        let rest = self.high * other.low + self.low * other.high;
        Self::sum(p.high, p.low + rest)
    }

    fn over(self, divisor: f64) -> Self {
        let high = self.high / divisor;
        let back = Self::product(high, divisor);
        let rest = (self.high - back.high) - back.low + self.low;
        Self::sum(high, rest / divisor)
    }
}

/// The natural logarithm of `0 < x < inf`.
fn ln_twice(x: f64) -> Twice {
    // As in `ln`, with more terms.
    let (x, below) = if x < f64::MIN_POSITIVE {
        (times_pow2(x, 54), 54)
    } else {
        (x, 0)
    };
    let mut e = ((x.to_bits() >> 52) & 0x7ff) as i64 - 1023;
    let mut m = times_pow2(x, -e);
    if m > std::f64::consts::SQRT_2 {
        m /= 2.0;
        e += 1;
    }
    // s = (m - 1) / (m + 1), and the quotient's own error; m - 1 is exact.
    let (f, g) = (m - 1.0, Twice::sum(m, 1.0));
    let first = f / g.high;
    let back = Twice::from(first).times(g);
    let s = Twice::sum(first, ((f - back.high) - back.low) / g.high);
    let z = s.times(s);
    let mut series = Twice::from(0.0);
    for j in (0..=15).rev() {
        series = series.times(z).plus(ONE.over(f64::from(2 * j + 1)));
    }
    let m = s.times(series);
    LN_2.times(Twice::from((e - below) as f64)).plus(m).plus(m)
}

/// The exponential function for `|x| <= 1000`.
fn exp_twice(x: Twice) -> f64 {
    let k = round(x.high * std::f64::consts::LOG2_E);
    let r = x.plus(LN_2.times(Twice::from(-k)));
    let mut sum = ONE;
    for j in (1..=20).rev() {
        sum = ONE.plus(r.times(sum).over(f64::from(j)));
    }
    times_pow2(sum.high, k as i64)
}

/// Remove whole turns before adding angles or taking multiples of them.
pub(super) fn reduced_angle(x: f64) -> f64 {
    let (q, r) = quarter_turns(x.abs());
    let angle = f64::from(q) * std::f64::consts::FRAC_PI_2 + r;
    if x < 0.0 { -angle } else { angle }
}

/// `x >= 0` as `(q, r)`: `x` is `q pi/2 + r` plus whole turns, `q` is below 4 and `|r|` at most
/// `pi/4`.
fn quarter_turns(x: f64) -> (u32, f64) {
    if x <= std::f64::consts::FRAC_PI_4 {
        return (0, x);
    }
    // x = m 2^e is m 2^(e - 2) 2/pi turns. The first e - 2 digits of 2/pi make whole turns
    // (Payne and Hanek), and the 192 after them give the remainder to 2^-128 turns. The table
    // begins with 64 zeros because e - 2 can be negative.
    let bits = x.to_bits();
    let m = u128::from(bits & ((1 << 52) - 1) | (1 << 52));
    let skip = (bits >> 52) as usize + 62 - 1075;
    let (word, bit) = (skip / 64, skip % 64);
    let digits = |i: usize| {
        let (a, b) = (TWO_OVER_PI[word + i], TWO_OVER_PI[word + i + 1]);
        u128::from(if bit == 0 {
            a
        } else {
            a << bit | b >> (64 - bit)
        })
    };
    let low = m * digits(1) + ((m * digits(2)) >> 64);
    let turn = ((m * digits(0) + (low >> 64)) << 64) | u128::from(low as u64);
    // The nearest multiple of a quarter turn, 2^126, and the rest times pi/2 from the 64
    // leading digits of both. No f64 but 0 is a multiple of a quarter turn.
    let q = turn.wrapping_add(1 << 125) >> 126;
    let rest = turn.wrapping_sub(q << 126) as i128;
    const HALF_PI: u128 = 0xc90f_daa2_2168_c235; // pi/2 * 2^63
    let size = rest.unsigned_abs().max(1);
    let zeros = size.leading_zeros();
    let product = ((size << zeros) >> 64) * HALF_PI;
    let r = times_pow2(product as f64, -125 - i64::from(zeros));
    (q as u32, if rest < 0 { -r } else { r })
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;

    /// Distance of two finite floats of one sign in units of the last place.
    fn ulps(a: f64, b: f64) -> u64 {
        assert_eq!(a.is_sign_negative(), b.is_sign_negative(), "{a} {b}");
        a.to_bits().abs_diff(b.to_bits())
    }

    /// How far the `pow` of the platform can be from ours. That of MinGW is wrong in more than its last place.
    const POW: u64 = if cfg!(all(windows, target_env = "gnu")) {
        1 << 10
    } else {
        2
    };

    #[test]
    fn functions_are_accurate_to_two_places() {
        let mut rng = Rng::new(415);
        for _ in 0..20_000 {
            // Magnitudes over the whole range, and close to 1.
            let x = f64::from_bits(rng.next_u64() >> 1).min(f64::MAX);
            let near = 1.0 + (rng.unit() - 0.5) * times_pow2(1.0, -(rng.below(50) as i64));
            for x in [x, near] {
                if x > 0.0 && x != 1.0 {
                    assert!(ulps(ln(x), x.ln()) <= 2, "ln {x:e}");
                }
            }
            let small = (rng.unit() - 0.5) * times_pow2(1.0, -(rng.below(200) as i64));
            assert!(ulps(ln_1p(small), small.ln_1p()) <= 2, "ln_1p {small:e}");
            let p = -rng.unit();
            assert!(ulps(ln_1p(p), p.ln_1p()) <= 2, "ln_1p {p:e}");
            let t = (rng.unit() - 0.5) * 1400.0;
            assert!(ulps(exp(t), t.exp()) <= 2, "exp {t}");
            assert!(ulps(exp(small), small.exp()) <= 2, "exp {small:e}");
            let (a, b) = (rng.unit() - 0.5, rng.unit() * near);
            for e in [-1000, 0, 1000] {
                let (a, b) = (times_pow2(a, e), times_pow2(b, e));
                assert!(ulps(hypot(a, b), a.hypot(b)) <= 2, "hypot {a:e} {b:e}");
            }
            assert!(ulps(cbrt(x), x.cbrt()) <= 2, "cbrt {x:e}");
            // The platform's functions are precise for small angles only.
            let ((s, c), (sin, cos)) = (sin_cos(t / 7.0), (t / 7.0).sin_cos());
            assert!(
                (s - sin).abs() < 3e-16 && (c - cos).abs() < 3e-16,
                "sin_cos {t}"
            );
            let t = t / 7.0;
            assert!(ulps(tan(t), t.tan()) <= 3, "tan {t}");
            assert!(ulps(cot(t), 1.0 / t.tan()) <= 4, "cot {t}");
            assert!(ulps(tan(small), small.tan()) <= 3, "tan {small:e}");
            let u = 2.0 * rng.unit() - 1.0;
            for u in [u, small, u.signum() * near.min(2.0 - near)] {
                assert!(ulps(asin(u), u.asin()) <= 2, "asin {u:e}");
                assert!(ulps(acos(u), u.acos()) <= 2, "acos {u:e}");
            }
            for (y, x) in [(u, small), (small, -near), (x, -near), (-t, 1.0), (x, a)] {
                assert!(ulps(atan2(y, x), y.atan2(x)) <= 2, "atan2 {y:e} {x:e}");
            }
            for x in [x, near] {
                assert!(ulps(log10(x), x.log10()) <= 2, "log10 {x:e}");
            }
            for (x, y) in [(x, small), (x, t / 50.0), (near, t * 1e4), (b, t)] {
                assert!(ulps(pow(x, y), x.powf(y)) <= POW, "pow {x:e} {y:e}");
            }
        }
    }

    #[test]
    fn limits_follow_the_mathematics() {
        assert_eq!((ln(1.0), exp(0.0), hypot(0.0, -3.0)), (0.0, 1.0, 3.0));
        assert_eq!(
            (ln(0.0), ln(f64::INFINITY)),
            (f64::NEG_INFINITY, f64::INFINITY)
        );
        assert!(ln(-1.0).is_nan() && ln(f64::NAN).is_nan() && exp(f64::NAN).is_nan());
        assert_eq!(ln_1p(-1.0), f64::NEG_INFINITY);
        assert_eq!(
            (exp(710.0), exp(f64::INFINITY)),
            (f64::INFINITY, f64::INFINITY)
        );
        assert_eq!((exp(-746.0), exp(f64::NEG_INFINITY)), (0.0, 0.0));
        assert_eq!(hypot(f64::INFINITY, 1.0), f64::INFINITY);
        // Subnormal numbers.
        assert!((ln(5e-324) + 744.4400719213812).abs() < 1e-12);
        assert!((exp(-740.0) / 4.199558e-322 - 1.0).abs() < 0.02);
        assert_eq!((cbrt(-27.0), cbrt(1.0), cbrt(0.0)), (-3.0, 1.0, 0.0));
        assert_eq!(cbrt(f64::NEG_INFINITY), f64::NEG_INFINITY);
        assert!((cbrt(5e-324) / 1.7031839360032603e-108 - 1.0).abs() < 1e-15);
        assert_eq!(sin_cos(0.0), (0.0, 1.0));
        // The functions are odd, at a zero too.
        assert_eq!(sin_cos(-0.0).0.to_bits(), (-sin_cos(0.0).0).to_bits());
        assert_eq!(tan(-0.0).to_bits(), (-0.0_f64).to_bits());
        assert_eq!((cot(0.0), cot(-0.0)), (f64::INFINITY, f64::NEG_INFINITY));
        assert!(sin_cos(f64::INFINITY).0.is_nan());
    }

    #[test]
    fn powers_and_angles_are_exact_where_they_can_be() {
        for n in -22..=308 {
            assert_eq!(log10(format!("1e{n}").parse().unwrap()), f64::from(n));
        }
        for base in 2..=40u64 {
            let (mut power, mut n) = (base, 1);
            while power < 1 << 53 {
                let (b, p) = (base as f64, power as f64);
                assert_eq!(pow(b, f64::from(n)), p, "{base} {n}");
                assert_eq!(pow(p, 1.0 / f64::from(n)).round(), b);
                assert_eq!(pow(-b, f64::from(n)), if n % 2 == 1 { -p } else { p });
                (power, n) = (power * base, n + 1);
            }
        }
        for e in -1074..=1023 {
            assert_eq!(pow(2.0, f64::from(e)), times_pow2(1.0, e.into()), "{e}");
        }
        // The special cases, as the platform's `pow` and `atan2` have them.
        let odd = [
            0.0,
            0.5,
            1.0,
            2.0,
            3.0,
            2.5,
            1e300,
            9007199254740993.0,
            f64::MIN_POSITIVE,
            5e-324,
            f64::INFINITY,
            f64::NAN,
        ];
        let odd = odd.iter().flat_map(|x| [*x, -*x]).collect::<Vec<_>>();
        let same = |a: f64, b: f64, most: u64| {
            a.is_nan() && b.is_nan() || a.to_bits().abs_diff(b.to_bits()) <= most
        };
        for (&x, &y) in odd.iter().flat_map(|x| odd.iter().map(move |y| (x, y))) {
            assert!(
                same(pow(x, y), x.powf(y), POW / 2),
                "pow {x:e} {y:e}: {:e}",
                pow(x, y)
            );
            assert!(same(atan2(x, y), x.atan2(y), 1), "atan2 {x:e} {y:e}");
        }
        assert_eq!(atan2(1.0, 1.0), std::f64::consts::FRAC_PI_4);
        assert_eq!(
            (acos(-1.0), asin(1.0)),
            (std::f64::consts::PI, std::f64::consts::FRAC_PI_2)
        );
        assert!(asin(1.5).is_nan() && acos(-1.5).is_nan() && log10(-1.0).is_nan());
        assert_eq!((log10(0.0), cot(0.0)), (f64::NEG_INFINITY, f64::INFINITY));
    }

    /// Large angles and angles close to a multiple of a quarter turn, against values computed in
    /// integers with 2600 binary digits of `pi`.
    #[test]
    fn angles_of_every_size_are_reduced_exactly() {
        use std::f64::consts::{FRAC_PI_2, PI};
        for (angle, sin, cos) in [
            (PI, 1.2246467991473532e-16, -1.0),
            (FRAC_PI_2, 1.0, 6.123233995736766e-17),
            (314.1592653589793, 1.964386723728472e-15, 1.0),
            (100000.0, 0.03574879797201651, -0.9993608074382124),
            (1e22, -0.8522008497671888, 0.523214785395139),
            (5.319372648326541e255, 1.0, -4.687165924254628e-19),
            (
                1.7976931348623157e308,
                0.004961954789184062,
                -0.9999876894265599,
            ),
            (9.313225746154785e-10, 9.313225746154785e-10, 1.0),
            (1.0, 0.8414709848078965, 0.5403023058681398),
        ] {
            let (s, c) = sin_cos(angle);
            assert!(
                ulps(s, sin) <= 2 && ulps(c, cos) <= 2,
                "{angle:e}: {s:e} {c:e}"
            );
            assert_eq!(sin_cos(-angle), (-s, c));
        }
    }

    /// The bits of these results are the same wherever this test runs.
    #[test]
    fn results_are_the_same_on_every_platform() {
        let mut rng = Rng::new(1);
        let mut hash = 0u64;
        for _ in 0..10_000 {
            let (x, y) = (rng.unit(), (rng.unit() - 0.5) * 1500.0);
            let (sin, cos) = sin_cos(y * y);
            for value in [ln(x), ln_1p(-x), exp(y), hypot(x, y), cbrt(y), sin, cos] {
                hash = hash.rotate_left(5) ^ value.to_bits().wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
        }
        assert_eq!(hash, 0x0f76_0b43_d647_38d5, "{hash:#018x}");
        let mut hash = 0u64;
        for _ in 0..10_000 {
            let (x, y) = (rng.unit(), (rng.unit() - 0.5) * 1500.0);
            for value in [
                log10(x),
                pow(x, y),
                tan(y),
                cot(y),
                asin(x),
                acos(-x),
                atan2(y, x - 0.5),
            ] {
                hash = hash.rotate_left(5) ^ value.to_bits().wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
        }
        assert_eq!(hash, 0x8ac0_6015_ba1b_de3b, "{hash:#018x}");
    }

    /// Subnormal numbers, negative zero, infinity and the ends of the range.
    #[test]
    fn powers_of_two_scale_to_exact_bits() {
        let least = f64::from_bits(1);
        for (x, e, want) in [
            (-0.0, 5, -0.0),
            (-0.0, -5000, -0.0),
            (-1.0, -1074, -least),
            (-1.0, -1076, -0.0),
            (least, 2097, 2f64.powi(1023)),
            (1.5, 1023, 1.5 * 2f64.powi(1023)),
            (1.0, 1024, f64::INFINITY),
            (3.0, -1074, f64::from_bits(3)),
            (f64::NEG_INFINITY, -3000, f64::NEG_INFINITY),
            (
                f64::from_bits(0x3d04_abf9_44c4_ff07),
                -1023,
                f64::from_bits(21),
            ),
        ] {
            assert_eq!(times_pow2(x, e).to_bits(), want.to_bits(), "{x:e} {e}");
        }
    }
}
