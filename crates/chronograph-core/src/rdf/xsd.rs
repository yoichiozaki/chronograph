//! The XSD value space of RDF literals: parsing, well-formedness, canonical forms and the value
//! comparisons of the XPath/SPARQL operator mapping.
//!
//! Supported datatypes: `xsd:string`; `xsd:boolean`; `xsd:decimal` and `xsd:integer` with its
//! derived types (`long`, `int`, `short`, `byte`, `nonNegativeInteger`, `unsignedLong`, ...),
//! all exact at any size; `xsd:float` and `xsd:double` (IEEE 754); `xsd:date`, `xsd:dateTime`
//! and `xsd:dateTimeStamp` with optional time zones. Other datatypes are *unrecognized*:
//! [`parse`] returns `None` for them.
//!
//! Lexical forms follow XSD 1.1 strictly: no leading or trailing white space. A year is a 64-bit
//! integer: a date or time whose year does not fit is well-formed, but [`parse`] cannot give its
//! value. Comparisons follow XPath: numbers are promoted (integer → decimal → float → double) and
//! compared by value, strings by code point, `false < true`, and dates and times on the time line,
//! where a value without a time zone is compared with one that has a time zone only when they are
//! more than 14 hours apart (otherwise the order is indeterminate, `None`). Values of different
//! kinds are incomparable (`None`).
//!
//! ```
//! use std::cmp::Ordering;
//! use chronograph_core::rdf::xsd;
//!
//! let big = xsd::parse("123456789012345678901234567890", xsd::INTEGER).unwrap()?;
//! let half = xsd::parse("0.5", xsd::DECIMAL).unwrap()?;
//! let one = xsd::parse("1.0E0", xsd::DOUBLE).unwrap()?;
//! assert_eq!(xsd::compare(&half, &one), Some(Ordering::Less));
//! assert_eq!(xsd::compare(&big, &one), Some(Ordering::Greater));
//! assert_eq!(xsd::is_well_formed("300", xsd::BYTE), Some(false));
//! assert_eq!(xsd::is_well_formed("x", "http://example.org/custom"), None);
//! let a = xsd::parse("2024-01-01T00:00:00Z", xsd::DATE_TIME).unwrap()?;
//! let b = xsd::parse("2024-01-01T09:00:00+09:00", xsd::DATE_TIME).unwrap()?;
//! assert_eq!(xsd::equal(&a, &b), Some(true));
//! # Ok::<(), chronograph_core::Error>(())
//! ```

use std::cmp::Ordering;
use std::fmt;

use crate::error::{Error, Result};

/// The XSD namespace.
pub const NS: &str = "http://www.w3.org/2001/XMLSchema#";
/// `xsd:string`.
pub const STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
/// `xsd:boolean`.
pub const BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";
/// `xsd:decimal`.
pub const DECIMAL: &str = "http://www.w3.org/2001/XMLSchema#decimal";
/// `xsd:integer`.
pub const INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
/// `xsd:float`.
pub const FLOAT: &str = "http://www.w3.org/2001/XMLSchema#float";
/// `xsd:double`.
pub const DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";
/// `xsd:date`.
pub const DATE: &str = "http://www.w3.org/2001/XMLSchema#date";
/// `xsd:dateTime`.
pub const DATE_TIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";
/// `xsd:dateTimeStamp` (a `dateTime` with a required time zone).
pub const DATE_TIME_STAMP: &str = "http://www.w3.org/2001/XMLSchema#dateTimeStamp";
/// `xsd:nonPositiveInteger`.
pub const NON_POSITIVE_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#nonPositiveInteger";
/// `xsd:negativeInteger`.
pub const NEGATIVE_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#negativeInteger";
/// `xsd:long`.
pub const LONG: &str = "http://www.w3.org/2001/XMLSchema#long";
/// `xsd:int`.
pub const INT: &str = "http://www.w3.org/2001/XMLSchema#int";
/// `xsd:short`.
pub const SHORT: &str = "http://www.w3.org/2001/XMLSchema#short";
/// `xsd:byte`.
pub const BYTE: &str = "http://www.w3.org/2001/XMLSchema#byte";
/// `xsd:nonNegativeInteger`.
pub const NON_NEGATIVE_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#nonNegativeInteger";
/// `xsd:unsignedLong`.
pub const UNSIGNED_LONG: &str = "http://www.w3.org/2001/XMLSchema#unsignedLong";
/// `xsd:unsignedInt`.
pub const UNSIGNED_INT: &str = "http://www.w3.org/2001/XMLSchema#unsignedInt";
/// `xsd:unsignedShort`.
pub const UNSIGNED_SHORT: &str = "http://www.w3.org/2001/XMLSchema#unsignedShort";
/// `xsd:unsignedByte`.
pub const UNSIGNED_BYTE: &str = "http://www.w3.org/2001/XMLSchema#unsignedByte";
/// `xsd:positiveInteger`.
pub const POSITIVE_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#positiveInteger";

/// An exact decimal number: `(-1)^negative × digits × 10^(-scale)`, normalized (no leading
/// zeros, no trailing zeros after the point, zero is `0` with scale 0 and not negative).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Decimal {
    negative: bool,
    digits: Box<str>,
    scale: usize,
}

impl Decimal {
    fn new(negative: bool, int: &str, frac: &str) -> Decimal {
        let frac = frac.trim_end_matches('0');
        let mut digits = String::with_capacity(int.len() + frac.len());
        digits.push_str(int);
        digits.push_str(frac);
        let trimmed = digits.trim_start_matches('0');
        let digits: Box<str> = if trimmed.is_empty() {
            "0".into()
        } else {
            trimmed.into()
        };
        let zero = &*digits == "0";
        Decimal {
            negative: negative && !zero,
            scale: if zero { 0 } else { frac.len() },
            digits,
        }
    }

    /// Whether the value is negative.
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    /// Whether the value is an integer.
    pub fn is_integer(&self) -> bool {
        self.scale == 0
    }

    /// The canonical lexical form (XSD 1.1: integers without a decimal point, `0.5`, `-1.25`).
    pub fn canonical(&self) -> String {
        let mut out = String::new();
        if self.negative {
            out.push('-');
        }
        if self.scale == 0 {
            out.push_str(&self.digits);
        } else if self.digits.len() > self.scale {
            let k = self.digits.len() - self.scale;
            out.push_str(&self.digits[..k]);
            out.push('.');
            out.push_str(&self.digits[k..]);
        } else {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', self.scale - self.digits.len()));
            out.push_str(&self.digits);
        }
        out
    }

    fn cmp_magnitude(&self, other: &Decimal) -> Ordering {
        let s = self.scale.max(other.scale);
        let (la, lb) = (
            self.digits.len() + (s - self.scale),
            other.digits.len() + (s - other.scale),
        );
        if self.digits.as_ref() == "0" || other.digits.as_ref() == "0" {
            return (self.digits.as_ref() != "0").cmp(&(other.digits.as_ref() != "0"));
        }
        la.cmp(&lb).then_with(|| {
            padded(&self.digits, s - self.scale).cmp(padded(&other.digits, s - other.scale))
        })
    }

    fn to_f64(&self) -> f64 {
        self.canonical().parse().expect("decimal syntax")
    }

    fn to_f32(&self) -> f32 {
        self.canonical().parse().expect("decimal syntax")
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Decimal) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => self.cmp_magnitude(other),
            (true, true) => other.cmp_magnitude(self),
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Decimal) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// A calendar date, possibly with a time zone (`tz`: minutes east of UTC).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Date {
    /// The year (`0` is 1 BCE, as in XSD 1.1).
    pub year: i64,
    /// 1–12.
    pub month: u8,
    /// 1–31.
    pub day: u8,
    /// The time zone offset in minutes (−840..=840), if any.
    pub tz: Option<i16>,
}

/// A date and time, possibly with a time zone. `24:00:00` is stored as midnight of the next day.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DateTime {
    /// The date part (with the time zone).
    pub date: Date,
    /// 0–23.
    pub hour: u8,
    /// 0–59.
    pub minute: u8,
    /// 0–59.
    pub second: u8,
    /// Decimal digits of the fraction of a second, without trailing zeros (empty for none).
    pub fraction: Box<str>,
}

/// The value of a literal of a supported datatype.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `xsd:string`.
    String(String),
    /// `xsd:boolean`.
    Boolean(bool),
    /// `xsd:integer` and its derived types (an integral [`Decimal`]).
    Integer(Decimal),
    /// `xsd:decimal`.
    Decimal(Decimal),
    /// `xsd:float`.
    Float(f32),
    /// `xsd:double`.
    Double(f64),
    /// `xsd:date`.
    Date(Date),
    /// `xsd:dateTime` and `xsd:dateTimeStamp`.
    DateTime(DateTime),
}

impl Value {
    /// The primitive datatype of the value (`xsd:integer` for the integer family).
    pub fn datatype(&self) -> &'static str {
        match self {
            Value::String(_) => STRING,
            Value::Boolean(_) => BOOLEAN,
            Value::Integer(_) => INTEGER,
            Value::Decimal(_) => DECIMAL,
            Value::Float(_) => FLOAT,
            Value::Double(_) => DOUBLE,
            Value::Date(_) => DATE,
            Value::DateTime(_) => DATE_TIME,
        }
    }

    /// The canonical lexical form of the value in its primitive datatype.
    pub fn canonical(&self) -> String {
        match self {
            Value::String(s) => s.clone(),
            Value::Boolean(b) => b.to_string(),
            Value::Integer(d) | Value::Decimal(d) => d.canonical(),
            Value::Float(x) => float_canonical(
                format!("{x:e}"),
                x.is_nan(),
                x.is_infinite(),
                x.is_sign_negative(),
            ),
            Value::Double(x) => double_canonical(*x),
            Value::Date(d) => {
                let mut out = year_month_day(d);
                push_tz(&mut out, d.tz);
                out
            }
            Value::DateTime(t) => {
                let mut out = year_month_day(&t.date);
                out.push_str(&format!("T{:02}:{:02}:{:02}", t.hour, t.minute, t.second));
                if !t.fraction.is_empty() {
                    out.push('.');
                    out.push_str(&t.fraction);
                }
                push_tz(&mut out, t.date.tz);
                out
            }
        }
    }
}

/// The canonical lexical form of an `xsd:double` (`1.0E0`, `-2.5E-3`, `0.0E0`, `-0.0E0`, `INF`,
/// `-INF`, `NaN`), with the fewest digits that read back as the same value.
pub fn double_canonical(x: f64) -> String {
    float_canonical(
        format!("{x:e}"),
        x.is_nan(),
        x.is_infinite(),
        x.is_sign_negative(),
    )
}

fn float_canonical(sci: String, nan: bool, inf: bool, negative: bool) -> String {
    if nan {
        return "NaN".into();
    }
    if inf {
        return if negative { "-INF" } else { "INF" }.into();
    }
    let (mantissa, exponent) = sci.split_once('e').expect("scientific notation");
    let mut out = String::with_capacity(sci.len() + 3);
    out.push_str(mantissa);
    if !mantissa.contains('.') {
        out.push_str(".0");
    }
    out.push('E');
    out.push_str(exponent);
    out
}

fn year_month_day(d: &Date) -> String {
    let year = if d.year < 0 {
        format!("-{:04}", d.year.unsigned_abs())
    } else {
        format!("{:04}", d.year)
    };
    format!("{year}-{:02}-{:02}", d.month, d.day)
}

fn push_tz(out: &mut String, tz: Option<i16>) {
    match tz {
        None => {}
        Some(0) => out.push('Z'),
        Some(m) => {
            let sign = if m < 0 { '-' } else { '+' };
            let m = m.unsigned_abs();
            out.push_str(&format!("{sign}{:02}:{:02}", m / 60, m % 60));
        }
    }
}

fn ill_formed(lexical: &str, datatype: &str) -> Error {
    Error::InvalidArgument(format!(
        "{lexical:?} is not a valid lexical form of <{datatype}>"
    ))
}

/// Parses `[+-]?digits` into an integral decimal.
fn parse_integer(s: &str) -> Option<Decimal> {
    let (negative, digits) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| Decimal::new(negative, digits, ""))
}

/// Parses an XSD 1.1 decimal lexical form.
fn parse_decimal(s: &str) -> Option<Decimal> {
    let (negative, body) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let digits = |d: &str| d.bytes().all(|b| b.is_ascii_digit());
    (digits(int) && digits(frac) && !(int.is_empty() && frac.is_empty()) && !body.starts_with('+'))
        .then(|| Decimal::new(negative, int, frac))
}

/// Whether `s` matches the XSD lexical space of `float` / `double` (other than INF and NaN).
fn float_syntax(s: &str) -> bool {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |d: &str| d.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = digits(int) && digits(frac) && !(int.is_empty() && frac.is_empty());
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && digits(e)
    });
    mantissa_ok && exponent_ok
}

fn parse_special(s: &str) -> Option<f64> {
    match s {
        "INF" | "+INF" => Some(f64::INFINITY),
        "-INF" => Some(f64::NEG_INFINITY),
        "NaN" => Some(f64::NAN),
        _ => None,
    }
}

fn digits_n(s: &str, n: usize) -> Option<u32> {
    (s.len() == n && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().expect("digits"))
}

fn is_leap(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
    }
}

/// Parses `-?YYYY-MM-DD` and returns the date (without time zone) and the rest of the text. The
/// date is `None` if only its year does not fit in 64 bits.
fn parse_ymd(s: &str) -> Option<(Option<Date>, &str)> {
    let body = s.strip_prefix('-').unwrap_or(s);
    let dash = body.find('-')?;
    let year_text = &body[..dash];
    if year_text.len() < 4
        || !year_text.bytes().all(|b| b.is_ascii_digit())
        || (year_text.len() > 4 && year_text.starts_with('0'))
    {
        return None;
    }
    // With the sign, which only the smallest year needs. "-0000" is the year zero.
    let year = s[..s.len() - body.len() + dash].parse::<i64>().ok();
    // Leap years repeat every 400 years, so the last four digits decide.
    let in_cycle: i64 = year_text[dash - 4..].parse().ok()?;
    let rest = &body[dash + 1..];
    let month = digits_n(rest.get(..2)?, 2)? as u8;
    if rest.as_bytes().get(2) != Some(&b'-') {
        return None;
    }
    let day = digits_n(rest.get(3..5)?, 2)? as u8;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(in_cycle, month) {
        return None;
    }
    let date = year.map(|year| Date {
        year,
        month,
        day,
        tz: None,
    });
    Some((date, &rest[5..]))
}

/// Parses an optional time zone (`Z`, `+hh:mm`, `-hh:mm`) that must make up all of `s`.
fn parse_tz(s: &str) -> Option<Option<i16>> {
    if s.is_empty() {
        return Some(None);
    }
    if s == "Z" {
        return Some(Some(0));
    }
    let sign = match s.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    if s.len() != 6 || s.as_bytes()[3] != b':' {
        return None;
    }
    let (h, m) = (digits_n(&s[1..3], 2)?, digits_n(&s[4..6], 2)?);
    if m > 59 || h > 14 || (h == 14 && m != 0) {
        return None;
    }
    Some(Some(sign * (h * 60 + m) as i16))
}

/// `None` for a text that is no date, `Some(None)` for a year that does not fit in 64 bits.
fn parse_date(s: &str) -> Option<Option<Date>> {
    let (date, rest) = parse_ymd(s)?;
    let tz = parse_tz(rest)?;
    Some(date.map(|date| Date { tz, ..date }))
}

/// As [`parse_date`], for a date and time.
fn parse_date_time(s: &str, needs_tz: bool) -> Option<Option<DateTime>> {
    let (date, rest) = parse_ymd(s)?;
    let rest = rest.strip_prefix('T')?;
    let (hour, minute, second) = (
        digits_n(rest.get(..2)?, 2)?,
        digits_n(rest.get(3..5)?, 2)?,
        digits_n(rest.get(6..8)?, 2)?,
    );
    if rest.as_bytes()[2] != b':' || rest.as_bytes()[5] != b':' {
        return None;
    }
    let mut rest = &rest[8..];
    let mut fraction = "";
    if let Some(after) = rest.strip_prefix('.') {
        let n = after.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        fraction = after[..n].trim_end_matches('0');
        rest = &after[n..];
    }
    let tz = parse_tz(rest)?;
    if needs_tz && tz.is_none() {
        return None;
    }
    let date = date.map(|date| Date { tz, ..date });
    if hour == 24 {
        if minute != 0 || second != 0 || !fraction.is_empty() {
            return None;
        }
        // 24:00:00 is midnight at the end of the day: the next day's 00:00:00.
        let next = date.and_then(|date| next_day(&date));
        return Some(next.map(|date| DateTime {
            date,
            hour: 0,
            minute: 0,
            second: 0,
            fraction: "".into(),
        }));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(date.map(|date| DateTime {
        date,
        hour: hour as u8,
        minute: minute as u8,
        second: second as u8,
        fraction: fraction.into(),
    }))
}

/// The day after `d`, unless its year does not fit in 64 bits.
fn next_day(d: &Date) -> Option<Date> {
    let mut n = d.clone();
    if n.day < days_in_month(n.year, n.month) {
        n.day += 1;
    } else if n.month < 12 {
        n.month += 1;
        n.day = 1;
    } else {
        n.year = n.year.checked_add(1)?;
        n.month = 1;
        n.day = 1;
    }
    Some(n)
}

fn integer_range(datatype: &str) -> Option<(Option<i128>, Option<i128>)> {
    Some(match datatype {
        INTEGER => (None, None),
        NON_POSITIVE_INTEGER => (None, Some(0)),
        NEGATIVE_INTEGER => (None, Some(-1)),
        LONG => (Some(i64::MIN.into()), Some(i64::MAX.into())),
        INT => (Some(i32::MIN.into()), Some(i32::MAX.into())),
        SHORT => (Some(i16::MIN.into()), Some(i16::MAX.into())),
        BYTE => (Some(i8::MIN.into()), Some(i8::MAX.into())),
        NON_NEGATIVE_INTEGER => (Some(0), None),
        UNSIGNED_LONG => (Some(0), Some(u64::MAX.into())),
        UNSIGNED_INT => (Some(0), Some(u32::MAX.into())),
        UNSIGNED_SHORT => (Some(0), Some(u16::MAX.into())),
        UNSIGNED_BYTE => (Some(0), Some(u8::MAX.into())),
        POSITIVE_INTEGER => (Some(1), None),
        _ => return None,
    })
}

/// Whether `datatype` is one of the supported datatypes.
pub fn is_supported(datatype: &str) -> bool {
    matches!(
        datatype,
        STRING | BOOLEAN | DECIMAL | FLOAT | DOUBLE | DATE | DATE_TIME | DATE_TIME_STAMP
    ) || integer_range(datatype).is_some()
}

/// The value of the literal `lexical^^datatype`: `None` if the datatype is not supported,
/// `Some(Err(InvalidArgument))` if the lexical form is not in its lexical space (an ill-typed
/// literal), `Some(Err(LimitExceeded))` if it is, but the year of the value does not fit in 64
/// bits, `Some(Ok(value))` otherwise.
pub fn parse(lexical: &str, datatype: &str) -> Option<Result<Value>> {
    let bad = || Some(Err(ill_formed(lexical, datatype)));
    let beyond = || {
        Some(Err(Error::LimitExceeded(format!(
            "the year of {lexical:?} does not fit in 64 bits"
        ))))
    };
    if let Some((low, high)) = integer_range(datatype) {
        let Some(d) = parse_integer(lexical) else {
            return bad();
        };
        let within = |bound: i128, below: bool| {
            let b = Decimal::new(bound < 0, &bound.unsigned_abs().to_string(), "");
            if below { d >= b } else { d <= b }
        };
        if low.is_some_and(|l| !within(l, true)) || high.is_some_and(|h| !within(h, false)) {
            return bad();
        }
        return Some(Ok(Value::Integer(d)));
    }
    let value = match datatype {
        STRING => Value::String(lexical.to_string()),
        BOOLEAN => match lexical {
            "true" | "1" => Value::Boolean(true),
            "false" | "0" => Value::Boolean(false),
            _ => return bad(),
        },
        DECIMAL => match parse_decimal(lexical) {
            Some(d) => Value::Decimal(d),
            None => return bad(),
        },
        DOUBLE => match parse_special(lexical) {
            Some(x) => Value::Double(x),
            None if float_syntax(lexical) => Value::Double(lexical.parse().expect("float syntax")),
            None => return bad(),
        },
        FLOAT => match parse_special(lexical) {
            Some(x) => Value::Float(x as f32),
            None if float_syntax(lexical) => Value::Float(lexical.parse().expect("float syntax")),
            None => return bad(),
        },
        DATE => match parse_date(lexical) {
            Some(Some(d)) => Value::Date(d),
            Some(None) => return beyond(),
            None => return bad(),
        },
        DATE_TIME | DATE_TIME_STAMP => {
            match parse_date_time(lexical, datatype == DATE_TIME_STAMP) {
                Some(Some(t)) => Value::DateTime(t),
                Some(None) => return beyond(),
                None => return bad(),
            }
        }
        _ => return None,
    };
    Some(Ok(value))
}

/// Whether `lexical` is in the lexical space of `datatype`: `None` for unsupported datatypes.
pub fn is_well_formed(lexical: &str, datatype: &str) -> Option<bool> {
    parse(lexical, datatype).map(|r| matches!(r, Ok(_) | Err(Error::LimitExceeded(_))))
}

/// The canonical lexical form of `lexical^^datatype` in that datatype, if the datatype is
/// supported and the literal has a value that [`parse`] can give. For the integer family the form
/// is the integer's.
pub fn canonical_lexical(lexical: &str, datatype: &str) -> Option<String> {
    Some(parse(lexical, datatype)?.ok()?.canonical())
}

/// Numeric promotion target.
enum Num {
    Exact(Decimal),
    Float(f32),
    Double(f64),
}

fn numeric(v: &Value) -> Option<Num> {
    match v {
        Value::Integer(d) | Value::Decimal(d) => Some(Num::Exact(d.clone())),
        Value::Float(x) => Some(Num::Float(*x)),
        Value::Double(x) => Some(Num::Double(*x)),
        _ => None,
    }
}

fn compare_numbers(a: Num, b: Num) -> Option<Ordering> {
    match (a, b) {
        (Num::Exact(x), Num::Exact(y)) => Some(x.cmp(&y)),
        (Num::Double(x), y) => x.partial_cmp(&as_f64(y)),
        (x, Num::Double(y)) => as_f64(x).partial_cmp(&y),
        (Num::Float(x), y) => x.partial_cmp(&as_f32(y)),
        (x, Num::Float(y)) => as_f32(x).partial_cmp(&y),
    }
}

fn as_f64(n: Num) -> f64 {
    match n {
        Num::Exact(d) => d.to_f64(),
        Num::Float(x) => f64::from(x),
        Num::Double(x) => x,
    }
}

fn as_f32(n: Num) -> f32 {
    match n {
        Num::Exact(d) => d.to_f32(),
        Num::Float(x) => x,
        Num::Double(x) => x as f32,
    }
}

/// Days from 0000-03-01-based civil calendar to 1970-01-01 (proleptic Gregorian).
fn days_from_civil(year: i64, month: u8, day: u8) -> i128 {
    let y = i128::from(year) - i128::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i128::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i128::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds of the local time (as if UTC) and the fraction digits.
/// The seconds from 1970 to the start of a day, both in the time zone of the date.
fn start_of_day(d: &Date) -> i128 {
    days_from_civil(d.year, d.month, d.day) * 86_400
}
fn local_instant(t: &DateTime) -> (i128, &str) {
    let secs = start_of_day(&t.date)
        + i128::from(t.hour) * 3600
        + i128::from(t.minute) * 60
        + i128::from(t.second);
    (secs, &t.fraction)
}

fn cmp_instants(a: (i128, &str), b: (i128, &str)) -> Ordering {
    a.0.cmp(&b.0).then_with(|| {
        let n = a.1.len().max(b.1.len());
        let pad = |f: &str| {
            f.bytes()
                .chain(std::iter::repeat_n(b'0', n - f.len()))
                .collect::<Vec<u8>>()
        };
        pad(a.1).cmp(&pad(b.1))
    })
}

/// The digits of `d` followed by `k` zeros.
fn padded(d: &str, k: usize) -> impl Iterator<Item = u8> + '_ {
    d.bytes().chain(std::iter::repeat_n(b'0', k))
}

/// The instant `l` (local seconds and fraction) in UTC for time zone offset `tz` (minutes).
fn to_utc(l: (i128, &str), tz: i16) -> (i128, &str) {
    (l.0 - i128::from(tz) * 60, l.1)
}

/// The instant of a date or a date-time, one without a time zone as if in UTC: the seconds since
/// 1970 and the digits of the fraction. This is a total order for sorting; `compare` leaves values
/// open whose time zone matters.
pub(crate) fn instant_as_utc(v: &Value) -> Option<(i128, &str)> {
    let (local, tz) = match v {
        Value::DateTime(t) => (local_instant(t), t.date.tz),
        Value::Date(d) => ((start_of_day(d), ""), d.tz),
        _ => return None,
    };
    Some(to_utc(local, tz.unwrap_or(0)))
}
fn compare_date_times(a: &DateTime, b: &DateTime) -> Option<Ordering> {
    let (la, lb) = (local_instant(a), local_instant(b));
    let utc = to_utc;
    match (a.date.tz, b.date.tz) {
        (Some(x), Some(y)) => Some(cmp_instants(utc(la, x), utc(lb, y))),
        (None, None) => Some(cmp_instants(la, lb)),
        (None, Some(y)) => {
            let q = utc(lb, y);
            const H14: i128 = 14 * 3600;
            if cmp_instants((la.0 + H14, la.1), q) == Ordering::Less {
                Some(Ordering::Less)
            } else if cmp_instants((la.0 - H14, la.1), q) == Ordering::Greater {
                Some(Ordering::Greater)
            } else {
                None
            }
        }
        (Some(_), None) => compare_date_times(b, a).map(Ordering::reverse),
    }
}

fn start_of(d: &Date) -> DateTime {
    DateTime {
        date: d.clone(),
        hour: 0,
        minute: 0,
        second: 0,
        fraction: "".into(),
    }
}

/// The order of two values under the XPath/SPARQL operator mapping, `None` when they are
/// incomparable: values of different kinds, a NaN, or date/time values whose order depends on an
/// unknown time zone.
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    if let (Some(x), Some(y)) = (numeric(a), numeric(b)) {
        return compare_numbers(x, y);
    }
    match (a, b) {
        (Value::String(x), Value::String(y)) => Some(x.as_str().cmp(y.as_str())),
        (Value::Boolean(x), Value::Boolean(y)) => Some(x.cmp(y)),
        (Value::DateTime(x), Value::DateTime(y)) => compare_date_times(x, y),
        (Value::Date(x), Value::Date(y)) => compare_date_times(&start_of(x), &start_of(y)),
        _ => None,
    }
}

/// Value equality under the operator mapping: `None` for incomparable kinds and indeterminate
/// date/time comparisons; a NaN is equal to nothing (`Some(false)`).
pub fn equal(a: &Value, b: &Value) -> Option<bool> {
    if let (Some(x), Some(y)) = (numeric(a), numeric(b)) {
        return Some(compare_numbers(x, y) == Some(Ordering::Equal));
    }
    compare(a, b).map(|o| o == Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(lexical: &str, datatype: &str) -> Value {
        parse(lexical, datatype).unwrap().unwrap()
    }

    #[test]
    fn integers_are_exact_beyond_64_bits() {
        let a = v("+00012345678901234567890123", INTEGER);
        let b = v("12345678901234567890124", INTEGER);
        assert_eq!(a.canonical(), "12345678901234567890123");
        assert_eq!(compare(&a, &b), Some(Ordering::Less));
        assert_eq!(v("-0", INTEGER).canonical(), "0");
        assert_eq!(
            compare(&v("-5", INTEGER), &v("-12", INTEGER)),
            Some(Ordering::Greater)
        );
        assert_eq!(
            is_well_formed("18446744073709551615", UNSIGNED_LONG),
            Some(true)
        );
        assert_eq!(
            is_well_formed("18446744073709551616", UNSIGNED_LONG),
            Some(false)
        );
        assert_eq!(is_well_formed("-129", BYTE), Some(false));
        assert_eq!(is_well_formed("-128", BYTE), Some(true));
        assert_eq!(is_well_formed("0", POSITIVE_INTEGER), Some(false));
        assert_eq!(is_well_formed(" 1", INTEGER), Some(false));
        assert_eq!(is_well_formed("1.0", INTEGER), Some(false));
    }

    #[test]
    fn decimals_compare_exactly_and_promote() {
        assert_eq!(v("1.50", DECIMAL).canonical(), "1.5");
        assert_eq!(v("1.0", DECIMAL).canonical(), "1");
        assert_eq!(v("-.05", DECIMAL).canonical(), "-0.05");
        assert_eq!(v("5.", DECIMAL).canonical(), "5");
        assert_eq!(equal(&v("1", INTEGER), &v("1.000", DECIMAL)), Some(true));
        assert_eq!(
            compare(
                &v("0.1000000000000000000000000001", DECIMAL),
                &v("0.1", DECIMAL)
            ),
            Some(Ordering::Greater)
        );
        // 0.1 as a double is 0.1000000000000000055...: promotion to double makes them equal.
        assert_eq!(equal(&v("0.1", DECIMAL), &v("0.1", DOUBLE)), Some(true));
        assert_eq!(equal(&v("0.1", FLOAT), &v("0.1", DOUBLE)), Some(false));
        assert_eq!(compare(&v("NaN", DOUBLE), &v("1", INTEGER)), None);
        assert_eq!(equal(&v("NaN", DOUBLE), &v("NaN", DOUBLE)), Some(false));
        assert_eq!(
            compare(&v("-INF", DOUBLE), &v("-1e308", DOUBLE)),
            Some(Ordering::Less)
        );
        assert_eq!(is_well_formed("1e", DOUBLE), Some(false));
        assert_eq!(is_well_formed("inf", DOUBLE), Some(false));
        assert_eq!(is_well_formed(".", DECIMAL), Some(false));
        assert_eq!(is_well_formed("+-1", DECIMAL), Some(false));
    }

    #[test]
    fn doubles_have_shortest_canonical_forms() {
        for (x, s) in [
            (1.0, "1.0E0"),
            (0.1, "1.0E-1"),
            (-0.0, "-0.0E0"),
            (0.0, "0.0E0"),
            (1e300, "1.0E300"),
            (123.456, "1.23456E2"),
            (f64::INFINITY, "INF"),
        ] {
            assert_eq!(double_canonical(x), s);
            assert_eq!(v(s, DOUBLE), Value::Double(x));
        }
        assert_eq!(v("1.5", FLOAT).canonical(), "1.5E0");
    }

    #[test]
    fn dates_and_times_follow_the_partial_order() {
        let t = |s| v(s, DATE_TIME);
        assert_eq!(
            compare(&t("2024-01-01T00:00:00Z"), &t("2023-12-31T20:00:00-04:00")),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare(&t("2024-01-01T00:00:00"), &t("2024-01-01T00:00:00Z")),
            None
        );
        // A time without a zone is anywhere within ±14 hours of UTC.
        assert_eq!(
            compare(&t("2024-01-01T00:00:00"), &t("2024-01-01T13:59:59Z")),
            None
        );
        assert_eq!(
            compare(&t("2024-01-01T00:00:00"), &t("2024-01-01T14:00:01Z")),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare(&t("2024-01-01T00:00:00"), &t("2024-01-02T00:00:01Z")),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare(&t("2024-01-03T00:00:00"), &t("2024-01-02T00:00:00Z")),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare(&t("2024-01-01T10:00:00.5"), &t("2024-01-01T10:00:00.50")),
            Some(Ordering::Equal)
        );
        assert_eq!(
            t("2024-12-31T24:00:00Z").canonical(),
            "2025-01-01T00:00:00Z"
        );
        assert_eq!(
            t("-0044-03-15T12:00:00.250+01:00").canonical(),
            "-0044-03-15T12:00:00.25+01:00"
        );
        assert_eq!(is_well_formed("2023-02-29", DATE), Some(false));
        assert_eq!(is_well_formed("2024-02-29", DATE), Some(true));
        assert_eq!(is_well_formed("0000-02-29", DATE), Some(true));
        assert_eq!(is_well_formed("-0000-01-01", DATE), Some(true));
        assert_eq!(is_well_formed("02024-01-01", DATE), Some(false));
        assert_eq!(
            is_well_formed("2024-01-01T00:00:00+14:01", DATE_TIME),
            Some(false)
        );
        assert_eq!(
            is_well_formed("2024-01-01T00:00:00", DATE_TIME_STAMP),
            Some(false)
        );
        assert_eq!(
            is_well_formed("2024-01-01T24:00:01", DATE_TIME),
            Some(false)
        );
        assert_eq!(
            compare(&v("2024-01-01", DATE), &v("2024-01-01Z", DATE)),
            None
        );
        assert_eq!(
            compare(&v("2024-01-02", DATE), &v("2024-01-01Z", DATE)),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare(&v("2024-01-01", DATE), &t("2024-01-01T00:00:00")),
            None
        );
    }

    #[test]
    fn the_year_zero_has_two_spellings() {
        for (rest, datatype) in [
            ("-01-01", DATE),
            ("-02-29Z", DATE),
            ("-02-29T12:00:00", DATE_TIME),
            ("-12-31T23:59:59.5+09:00", DATE_TIME_STAMP),
        ] {
            let (plain, signed) = (format!("0000{rest}"), format!("-0000{rest}"));
            assert_eq!(v(&signed, datatype), v(&plain, datatype));
            assert_eq!(v(&signed, datatype).canonical(), plain);
        }
        assert_eq!(
            v("-0001-12-31T24:00:00Z", DATE_TIME),
            v("-0000-01-01T00:00:00Z", DATE_TIME)
        );
        for bad in ["-0000-02-30", "-00000-01-01", "-000-01-01", "--0000-01-01"] {
            assert_eq!(is_well_formed(bad, DATE), Some(false), "{bad}");
        }
    }

    #[test]
    fn a_year_that_does_not_fit_is_a_limit_and_not_ill_typed() {
        let (max, min) = (i64::MAX, i64::MIN);
        for (text, canonical) in [
            (
                "999999999999999999-12-31T24:00:00Z".to_string(),
                "1000000000000000000-01-01T00:00:00Z".to_string(),
            ),
            (
                format!("{}-12-31T24:00:00Z", max - 1),
                format!("{max}-01-01T00:00:00Z"),
            ),
            (
                format!("{min}-12-31T24:00:00Z"),
                format!("{}-01-01T00:00:00Z", min + 1),
            ),
            (
                format!("{max}-12-31T23:59:59.9Z"),
                format!("{max}-12-31T23:59:59.9Z"),
            ),
        ] {
            let value = v(&text, DATE_TIME);
            assert_eq!(value.canonical(), canonical);
            assert_eq!(v(&canonical, DATE_TIME), value, "{text}");
            assert_eq!(compare(&value, &value), Some(Ordering::Equal));
        }
        let (above, below) = ("9223372036854775808", "-9223372036854775809");
        for (text, datatype) in [
            (format!("{above}-02-29"), DATE), // a leap year
            (format!("{below}-01-01Z"), DATE),
            (format!("{above}-01-01T00:00:00"), DATE_TIME),
            (format!("{below}-12-31T24:00:00Z"), DATE_TIME_STAMP),
            (format!("{max}-12-31T24:00:00Z"), DATE_TIME),
        ] {
            let result = parse(&text, datatype).unwrap();
            assert!(
                matches!(result, Err(Error::LimitExceeded(_))),
                "{text}: {result:?}"
            );
            assert_eq!(is_well_formed(&text, datatype), Some(true), "{text}");
            assert_eq!(canonical_lexical(&text, datatype), None, "{text}");
        }
        for (text, datatype) in [
            (format!("{above}-02-30"), DATE),
            ("9223372036854775809-02-29".to_string(), DATE),
            ("9223372036854775900-02-29".to_string(), DATE),
            (format!("0{above}-01-01"), DATE),
            (format!("{above}-01-01x"), DATE),
            (format!("{above}-01-01T24:00:01Z"), DATE_TIME),
            (format!("{above}-01-01T25:00:00Z"), DATE_TIME),
            (format!("{above}-01-01T00:00:00"), DATE_TIME_STAMP),
            (format!("{max}-12-31T24:00:00"), DATE_TIME_STAMP),
        ] {
            let result = parse(&text, datatype).unwrap();
            assert!(
                matches!(result, Err(Error::InvalidArgument(_))),
                "{text}: {result:?}"
            );
            assert_eq!(is_well_formed(&text, datatype), Some(false), "{text}");
        }
    }

    #[test]
    fn strings_booleans_and_kinds() {
        assert_eq!(
            compare(&v("a", STRING), &v("b", STRING)),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare(&v("0", BOOLEAN), &v("true", BOOLEAN)),
            Some(Ordering::Less)
        );
        assert_eq!(compare(&v("1", STRING), &v("1", INTEGER)), None);
        assert_eq!(equal(&v("1", STRING), &v("1", INTEGER)), None);
        assert_eq!(parse("x", "http://example.org/dt").map(|r| r.is_ok()), None);
        assert_eq!(is_well_formed("yes", BOOLEAN), Some(false));
    }
}
