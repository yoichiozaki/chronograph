//! The numeric types of SPARQL expressions (XPath's numeric tower): exact integers and
//! decimals of any size, `xsd:float` and `xsd:double`, with type promotion
//! (integer → decimal → float → double).
//!
//! Decimal division is exact when the quotient has a finite decimal expansion and is rounded
//! (half to even) to 28 significant digits otherwise. XPath requires at least 18.

use std::cmp::Ordering;
use std::str::FromStr;

use crate::bigint::BigInt;
use crate::rdf::xsd;

/// Significant digits of a decimal quotient without a finite expansion.
pub(crate) const DIVISION_DIGITS: u32 = 28;

/// An exact decimal: `mantissa / 10^scale`, without trailing zeros in the mantissa when
/// `scale > 0`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Dec {
    m: BigInt,
    s: u32,
}

pub(crate) fn pow10(n: u32) -> BigInt {
    if n <= 38 {
        return BigInt::from(10u128.pow(n));
    }
    let mut out = BigInt::from(10u128.pow(38));
    let mut left = n - 38;
    while left > 0 {
        let k = left.min(38);
        out = &out * &BigInt::from(10u128.pow(k));
        left -= k;
    }
    out
}

impl Dec {
    pub(crate) fn new(m: BigInt, s: u32) -> Dec {
        let mut d = Dec { m, s };
        d.normalize();
        d
    }

    pub(crate) fn from_int(m: BigInt) -> Dec {
        Dec { m, s: 0 }
    }

    fn normalize(&mut self) {
        if self.m.is_zero() {
            self.s = 0;
            return;
        }
        let ten = BigInt::from(10u64);
        while self.s > 0 {
            let (q, r) = self.m.div_rem(&ten).expect("nonzero");
            if !r.is_zero() {
                break;
            }
            self.m = q;
            self.s -= 1;
        }
    }

    /// Parses an XSD decimal lexical form (`[+-]?digits[.digits]`).
    pub(crate) fn parse(s: &str) -> Option<Dec> {
        let (neg, body) = match s.as_bytes().first()? {
            b'-' => (true, &s[1..]),
            b'+' => (false, &s[1..]),
            _ => (false, s),
        };
        let (int, frac) = body.split_once('.').unwrap_or((body, ""));
        let digits = |d: &str| d.bytes().all(|b| b.is_ascii_digit());
        if !(digits(int) && digits(frac)) || (int.is_empty() && frac.is_empty()) {
            return None;
        }
        let all = format!("{int}{frac}");
        let m = BigInt::from_str(if all.is_empty() { "0" } else { &all }).ok()?;
        let m = if neg { -m } else { m };
        Some(Dec::new(m, frac.len() as u32))
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.m.is_zero()
    }

    pub(crate) fn is_negative(&self) -> bool {
        self.m.is_negative()
    }

    pub(crate) fn is_integer(&self) -> bool {
        self.s == 0
    }

    /// The integer part (towards zero) if the value is integral.
    pub(crate) fn to_integer(&self) -> Option<BigInt> {
        self.is_integer().then(|| self.m.clone())
    }

    fn aligned(&self, other: &Dec) -> (BigInt, BigInt, u32) {
        let s = self.s.max(other.s);
        (
            &self.m * &pow10(s - self.s),
            &other.m * &pow10(s - other.s),
            s,
        )
    }

    pub(crate) fn add(&self, other: &Dec) -> Dec {
        let (a, b, s) = self.aligned(other);
        Dec::new(&a + &b, s)
    }

    pub(crate) fn sub(&self, other: &Dec) -> Dec {
        let (a, b, s) = self.aligned(other);
        Dec::new(&a - &b, s)
    }

    pub(crate) fn mul(&self, other: &Dec) -> Dec {
        Dec::new(&self.m * &other.m, self.s + other.s)
    }

    pub(crate) fn neg(&self) -> Dec {
        Dec {
            m: -&self.m,
            s: self.s,
        }
    }

    pub(crate) fn abs(&self) -> Dec {
        Dec {
            m: self.m.abs(),
            s: self.s,
        }
    }

    /// `self / other`: exact when the expansion is finite, else 28 significant digits; `None`
    /// for a zero divisor.
    pub(crate) fn div(&self, other: &Dec) -> Option<Dec> {
        if other.is_zero() {
            return None;
        }
        // self / other = (a / b) with a = m1 * 10^s2, b = m2 * 10^s1.
        let a = &self.m * &pow10(other.s);
        let b = &other.m * &pow10(self.s);
        if a.is_zero() {
            return Some(Dec::from_int(BigInt::zero()));
        }
        let g = a.gcd(&b);
        let (mut n, mut d) = (a.div_exact(&g), b.div_exact(&g));
        if d.is_negative() {
            n = -n;
            d = -d;
        }
        // Finite expansion iff d = 2^x 5^y.
        let (mut twos, mut fives, mut rest) = (0u32, 0u32, d.clone());
        let (two, five) = (BigInt::from(2u64), BigInt::from(5u64));
        loop {
            let (q, r) = rest.div_rem(&two).expect("nonzero");
            if !r.is_zero() {
                break;
            }
            rest = q;
            twos += 1;
        }
        loop {
            let (q, r) = rest.div_rem(&five).expect("nonzero");
            if !r.is_zero() {
                break;
            }
            rest = q;
            fives += 1;
        }
        if rest.is_one() {
            let s = twos.max(fives);
            let scaled = &n * &pow10(s);
            return Some(Dec::new(scaled.div_exact(&d), s));
        }
        // Round to DIVISION_DIGITS significant digits, half to even.
        let neg = n.is_negative();
        let n = n.abs();
        let int_digits = {
            let (q, _) = n.div_rem(&d).expect("nonzero");
            if q.is_zero() {
                0
            } else {
                q.to_string().len() as i64
            }
        };
        // Leading zeros after the point for |q| < 1.
        let mut scale: i64 = i64::from(DIVISION_DIGITS) - int_digits;
        if int_digits == 0 {
            // Find the first significant digit: n * 10^k / d >= 1.
            let mut k = 0i64;
            let mut t = n.clone();
            while t < d {
                t = &t * &BigInt::from(10u64);
                k += 1;
            }
            scale = i64::from(DIVISION_DIGITS) + k - 1;
        }
        let (num, den) = if scale >= 0 {
            (&n * &pow10(scale as u32), d.clone())
        } else {
            (n.clone(), &d * &pow10((-scale) as u32))
        };
        let (mut q, r) = num.div_rem(&den).expect("nonzero");
        let twice = &r * &BigInt::from(2u64);
        match twice.cmp(&den) {
            Ordering::Greater => q = &q + &BigInt::one(),
            Ordering::Equal if !q.is_even() => q = &q + &BigInt::one(),
            _ => {}
        }
        if neg {
            q = -q;
        }
        Some(if scale >= 0 {
            Dec::new(q, scale as u32)
        } else {
            Dec::from_int(&q * &pow10((-scale) as u32))
        })
    }

    pub(crate) fn floor(&self) -> Dec {
        if self.s == 0 {
            return self.clone();
        }
        let (q, r) = self.m.div_rem(&pow10(self.s)).expect("nonzero");
        let q = if r.is_negative() {
            &q - &BigInt::one()
        } else {
            q
        };
        Dec::from_int(q)
    }

    pub(crate) fn ceil(&self) -> Dec {
        self.neg().floor().neg()
    }

    /// `fn:round`: to the nearest integer, halves towards positive infinity.
    pub(crate) fn round(&self) -> Dec {
        let half = Dec::new(BigInt::from(5u64), 1);
        self.add(&half).floor()
    }

    pub(crate) fn to_f64(&self) -> f64 {
        self.lexical().parse().expect("decimal syntax")
    }

    pub(crate) fn to_f32(&self) -> f32 {
        self.lexical().parse().expect("decimal syntax")
    }

    /// The canonical form of XML Schema 1.0: a decimal point with at least one digit on each
    /// side (`2.0`, `-0.5`).
    pub(crate) fn lexical(&self) -> String {
        let neg = self.m.is_negative();
        let digits = self.m.abs().to_string();
        let s = self.s as usize;
        let mut out = String::with_capacity(digits.len() + 3);
        if neg {
            out.push('-');
        }
        if s == 0 {
            out.push_str(&digits);
            out.push_str(".0");
        } else if digits.len() > s {
            out.push_str(&digits[..digits.len() - s]);
            out.push('.');
            out.push_str(&digits[digits.len() - s..]);
        } else {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', s - digits.len()));
            out.push_str(&digits);
        }
        out
    }
}

impl Ord for Dec {
    fn cmp(&self, other: &Dec) -> Ordering {
        let (a, b, _) = self.aligned(other);
        a.cmp(&b)
    }
}

impl PartialOrd for Dec {
    fn partial_cmp(&self, other: &Dec) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A numeric value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Num {
    Int(BigInt),
    Dec(Dec),
    Float(f32),
    Double(f64),
}

/// The numeric operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

impl Num {
    /// The value of a numeric literal, `None` for other datatypes and ill-typed forms.
    pub(crate) fn parse(lexical: &str, datatype: &str) -> Option<Num> {
        match datatype {
            xsd::DECIMAL => Dec::parse(lexical).map(Num::Dec),
            xsd::DOUBLE | xsd::FLOAT => match xsd::parse(lexical, datatype)? {
                Ok(xsd::Value::Double(x)) => Some(Num::Double(x)),
                Ok(xsd::Value::Float(x)) => Some(Num::Float(x)),
                _ => None,
            },
            _ => {
                if !is_integer_type(datatype) {
                    return None;
                }
                // Validate the lexical form and range of derived types.
                match xsd::parse(lexical, datatype)? {
                    Ok(_) => {
                        let t = lexical.strip_prefix('+').unwrap_or(lexical);
                        BigInt::from_str(t).ok().map(Num::Int)
                    }
                    Err(_) => None,
                }
            }
        }
    }

    pub(crate) fn rank(&self) -> u8 {
        match self {
            Num::Int(_) => 0,
            Num::Dec(_) => 1,
            Num::Float(_) => 2,
            Num::Double(_) => 3,
        }
    }

    pub(crate) fn to_dec(&self) -> Option<Dec> {
        match self {
            Num::Int(i) => Some(Dec::from_int(i.clone())),
            Num::Dec(d) => Some(d.clone()),
            Num::Float(x) => f64_to_dec(f64::from(*x)),
            Num::Double(x) => f64_to_dec(*x),
        }
    }

    pub(crate) fn to_f64(&self) -> f64 {
        match self {
            Num::Int(i) => i.to_f64(),
            Num::Dec(d) => d.to_f64(),
            Num::Float(x) => f64::from(*x),
            Num::Double(x) => *x,
        }
    }

    pub(crate) fn to_f32(&self) -> f32 {
        match self {
            Num::Int(i) => i.to_string().parse().expect("integer syntax"),
            Num::Dec(d) => d.to_f32(),
            Num::Float(x) => *x,
            Num::Double(x) => *x as f32,
        }
    }

    /// The operation under XPath's promotion rules; `None` for an error (division of exact
    /// numbers by zero).
    pub(crate) fn op(op: Op, a: &Num, b: &Num) -> Option<Num> {
        let rank = a.rank().max(b.rank());
        Some(match rank {
            0 => {
                let (Num::Int(x), Num::Int(y)) = (a, b) else {
                    unreachable!("both integers")
                };
                match op {
                    Op::Add => Num::Int(x + y),
                    Op::Sub => Num::Int(x - y),
                    Op::Mul => Num::Int(x * y),
                    Op::Div => Num::Dec(Dec::from_int(x.clone()).div(&Dec::from_int(y.clone()))?),
                }
            }
            1 => {
                let (x, y) = (a.to_dec()?, b.to_dec()?);
                Num::Dec(match op {
                    Op::Add => x.add(&y),
                    Op::Sub => x.sub(&y),
                    Op::Mul => x.mul(&y),
                    Op::Div => x.div(&y)?,
                })
            }
            2 => {
                let (x, y) = (a.to_f32(), b.to_f32());
                Num::Float(match op {
                    Op::Add => x + y,
                    Op::Sub => x - y,
                    Op::Mul => x * y,
                    Op::Div => x / y,
                })
            }
            _ => {
                let (x, y) = (a.to_f64(), b.to_f64());
                Num::Double(match op {
                    Op::Add => x + y,
                    Op::Sub => x - y,
                    Op::Mul => x * y,
                    Op::Div => x / y,
                })
            }
        })
    }

    pub(crate) fn neg(&self) -> Num {
        match self {
            Num::Int(i) => Num::Int(-i),
            Num::Dec(d) => Num::Dec(d.neg()),
            Num::Float(x) => Num::Float(-x),
            Num::Double(x) => Num::Double(-x),
        }
    }

    /// The comparison of two numbers (`None` when a NaN is involved).
    pub(crate) fn compare(a: &Num, b: &Num) -> Option<Ordering> {
        match a.rank().max(b.rank()) {
            0 | 1 => Some(a.to_dec()?.cmp(&b.to_dec()?)),
            2 => a.to_f32().partial_cmp(&b.to_f32()),
            _ => a.to_f64().partial_cmp(&b.to_f64()),
        }
    }

    pub(crate) fn is_zero_or_nan(&self) -> bool {
        match self {
            Num::Int(i) => i.is_zero(),
            Num::Dec(d) => d.is_zero(),
            Num::Float(x) => *x == 0.0 || x.is_nan(),
            Num::Double(x) => *x == 0.0 || x.is_nan(),
        }
    }

    /// The datatype of the value.
    pub(crate) fn datatype(&self) -> &'static str {
        match self {
            Num::Int(_) => xsd::INTEGER,
            Num::Dec(_) => xsd::DECIMAL,
            Num::Float(_) => xsd::FLOAT,
            Num::Double(_) => xsd::DOUBLE,
        }
    }

    /// The canonical lexical form.
    pub(crate) fn lexical(&self) -> String {
        match self {
            Num::Int(i) => i.to_string(),
            Num::Dec(d) => d.lexical(),
            Num::Float(x) => xsd::Value::Float(*x).canonical(),
            Num::Double(x) => xsd::double_canonical(*x),
        }
    }

    pub(crate) fn abs(&self) -> Num {
        match self {
            Num::Int(i) => Num::Int(i.abs()),
            Num::Dec(d) => Num::Dec(d.abs()),
            Num::Float(x) => Num::Float(x.abs()),
            Num::Double(x) => Num::Double(x.abs()),
        }
    }

    pub(crate) fn floor(&self) -> Num {
        match self {
            Num::Int(_) => self.clone(),
            Num::Dec(d) => Num::Dec(d.floor()),
            Num::Float(x) => Num::Float(x.floor()),
            Num::Double(x) => Num::Double(x.floor()),
        }
    }

    pub(crate) fn ceil(&self) -> Num {
        match self {
            Num::Int(_) => self.clone(),
            Num::Dec(d) => Num::Dec(d.ceil()),
            Num::Float(x) => Num::Float(x.ceil()),
            Num::Double(x) => Num::Double(x.ceil()),
        }
    }

    /// `fn:round`: halves round towards positive infinity (`-2.5` gives `-2`), and a negative
    /// number that rounds to zero gives negative zero.
    pub(crate) fn round(&self) -> Num {
        fn round_f64(x: f64) -> f64 {
            // Adding a half first would round twice. The distance to the floor may be rounded too,
            // but never across a half.
            let floor = x.floor();
            if x - floor < 0.5 { floor } else { x.ceil() }
        }
        match self {
            Num::Int(_) => self.clone(),
            Num::Dec(d) => Num::Dec(d.round()),
            Num::Float(x) => Num::Float(round_f64(f64::from(*x)) as f32),
            Num::Double(x) => Num::Double(round_f64(*x)),
        }
    }
}

/// The exact decimal value of a finite double.
pub(crate) fn f64_to_dec(x: f64) -> Option<Dec> {
    if !x.is_finite() {
        return None;
    }
    let r = crate::rational::Rational::from_f64(x)?;
    let n = Dec::from_int(r.numer().clone());
    let d = Dec::from_int(r.denom().clone());
    // The denominator is a power of two, so the quotient is exact.
    n.div(&d)
}

/// Whether `datatype` is `xsd:integer` or one of its derived types.
pub(crate) fn is_integer_type(datatype: &str) -> bool {
    matches!(
        datatype,
        xsd::INTEGER
            | xsd::NON_POSITIVE_INTEGER
            | xsd::NEGATIVE_INTEGER
            | xsd::LONG
            | xsd::INT
            | xsd::SHORT
            | xsd::BYTE
            | xsd::NON_NEGATIVE_INTEGER
            | xsd::UNSIGNED_LONG
            | xsd::UNSIGNED_INT
            | xsd::UNSIGNED_SHORT
            | xsd::UNSIGNED_BYTE
            | xsd::POSITIVE_INTEGER
    )
}

/// Whether `datatype` is a numeric XSD datatype.
pub(crate) fn is_numeric_type(datatype: &str) -> bool {
    matches!(datatype, xsd::DECIMAL | xsd::FLOAT | xsd::DOUBLE) || is_integer_type(datatype)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Dec {
        Dec::parse(s).unwrap()
    }

    #[test]
    fn decimals_are_exact() {
        assert_eq!(d("1.50").lexical(), "1.5");
        assert_eq!(d("2").lexical(), "2.0");
        assert_eq!(d("-0.05").lexical(), "-0.05");
        assert_eq!(d("0.1").add(&d("0.2")), d("0.3"));
        assert_eq!(d("1").div(&d("4")).unwrap().lexical(), "0.25");
        assert_eq!(
            d("1").div(&d("3")).unwrap().lexical(),
            "0.3333333333333333333333333333"
        );
        assert_eq!(
            d("2").div(&d("3")).unwrap().lexical(),
            "0.6666666666666666666666666667"
        );
        assert_eq!(
            d("-200").div(&d("3")).unwrap().lexical(),
            "-66.66666666666666666666666667"
        );
        assert_eq!(
            d("1").div(&d("30000")).unwrap().lexical(),
            "0.00003333333333333333333333333333"
        );
        assert!(d("1").div(&d("0")).is_none());
        assert_eq!(d("2.5").round().lexical(), "3.0");
        assert_eq!(d("-2.5").round().lexical(), "-2.0");
        assert_eq!(d("-2.4").floor().lexical(), "-3.0");
        assert_eq!(d("-2.4").ceil().lexical(), "-2.0");
        assert!(d("0.10") == d("0.1"));
        assert!(d("-1") < d("0.5"));
        assert_eq!(f64_to_dec(0.5).unwrap().lexical(), "0.5");
        assert_eq!(
            f64_to_dec(0.1).unwrap().lexical(),
            "0.1000000000000000055511151231257827021181583404541015625"
        );
    }

    #[test]
    fn promotion_follows_xpath() {
        let i = Num::parse("7", xsd::INTEGER).unwrap();
        let two = Num::parse("2", xsd::INT).unwrap();
        assert_eq!(Num::op(Op::Div, &i, &two).unwrap().lexical(), "3.5");
        assert_eq!(Num::op(Op::Mul, &i, &two).unwrap().datatype(), xsd::INTEGER);
        let half = Num::parse("0.5", xsd::DOUBLE).unwrap();
        assert_eq!(Num::op(Op::Add, &i, &half).unwrap().lexical(), "7.5E0");
        assert!(Num::op(Op::Div, &i, &Num::Int(BigInt::zero())).is_none());
        assert_eq!(
            Num::op(Op::Div, &half, &Num::Int(BigInt::zero())).unwrap(),
            Num::Double(f64::INFINITY)
        );
        assert!(Num::parse("300", xsd::BYTE).is_none());
        assert!(Num::parse("1.5", xsd::INTEGER).is_none());
    }

    #[test]
    fn round_is_exact() {
        let odd = 4_503_599_627_370_497.0; // 2^52 + 1
        for (x, rounded) in [
            (0.5, 1.0),
            (0.5f64.next_down(), 0.0),
            (0.5f64.next_up(), 1.0),
            (1.5f64.next_down(), 1.0),
            (2.5, 3.0),
            (2.5f64.next_down(), 2.0),
            (-0.4, -0.0),
            (-0.5, -0.0),
            ((-0.5f64).next_down(), -1.0),
            ((-0.5f64).next_up(), -0.0),
            (-2.5, -2.0),
            ((-2.5f64).next_down(), -3.0),
            (odd, odd),
            (-odd, -odd),
            (odd - 1.5, odd - 1.0),
            (1.5 - odd, 2.0 - odd),
            (0.0, 0.0),
            (-0.0, -0.0),
            (f64::MAX, f64::MAX),
            (f64::INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, f64::NEG_INFINITY),
        ] {
            let Num::Double(r) = Num::Double(x).round() else {
                panic!("a double")
            };
            assert_eq!(r.to_bits(), rounded.to_bits(), "{x:e} rounds to {r:e}");
        }
        assert!(matches!(Num::Double(f64::NAN).round(), Num::Double(x) if x.is_nan()));
        let single = Num::Float(0.5f32.next_down()).round();
        assert_eq!(
            (single.datatype(), single.lexical().as_str()),
            (xsd::FLOAT, "0.0E0")
        );
        // Against the rounding of the exact decimal value.
        let mut bits = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..2000 {
            bits = bits.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            // Magnitudes from 2^-3 to 2^56, whose rounding is a double.
            let x = f64::from_bits(bits & !(0x7FF << 52) | (1020 + (bits >> 52) % 60) << 52);
            let exact = f64_to_dec(x).unwrap().round().to_f64();
            assert_eq!(Num::Double(x).round().to_f64(), exact, "{x:e}");
        }
    }
}
