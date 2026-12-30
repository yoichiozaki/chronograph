//! Values during evaluation, their comparisons and arithmetic.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use super::links::Trail;
use super::lists::{List, contains};
use super::syntax::{BinOp, MAX_DEPTH, RelPat};
use crate::algorithms::portable::{pow, times_pow2};
use crate::attrs::{Attrs, Value, node_labels};
use crate::bigint::{BigInt, ratio_to_f64};
use crate::cancel::poll_by;
use crate::error::{Error, Result};
use crate::fnv;
use crate::rational::Rational;

/// A value during evaluation: attribute values plus nodes and edges, identified by the node
/// numbers of the graph view being read (see [`super::view::GraphView`]); an edge is `(tail,
/// head)`, an undirected edge with the smaller ID first.
#[derive(Clone, Debug)]
pub(crate) enum V {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Arc<str>),
    List(List),
    Map(Shared<BTreeMap<Arc<str>, V>>),
    Node(u32),
    Edge(u32, u32),
    Path(Trail),
}

/// What a variable holds, or null, where a pattern or an expression says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    Node,
    Relationship,
    /// The list of the relationships that a variable length takes. (Messages call it a path, too.)
    Trail,
    /// The path of a whole pattern.
    Path,
    /// Another value, which has no attributes in the graph.
    Value,
}

impl Bound {
    /// What the variable of `rel` holds.
    pub(crate) fn of(rel: &RelPat) -> Bound {
        match rel.hops {
            None => Bound::Relationship,
            Some(_) => Bound::Trail,
        }
    }

    /// Whether it is a node or a relationship.
    pub(crate) fn has_attrs(self) -> bool {
        matches!(self, Bound::Node | Bound::Relationship)
    }
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Bound::Node => "node",
            Bound::Relationship => "relationship",
            Bound::Trail => "path",
            Bound::Path => "named path",
            Bound::Value => "value",
        })
    }
}

/// A list or a map, which a copy of the value does not copy: every row that a clause makes of one
/// row carries the values of that row, and one of them may be as long as the graph has nodes.
#[derive(Debug)]
pub(crate) struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    /// Whether both are the same one, and not only equal.
    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Where it is, if something else has it, too.
    pub(crate) fn shared_at(&self) -> Option<usize> {
        (Arc::strong_count(&self.0) > 1).then(|| Arc::as_ptr(&self.0).addr())
    }
}

impl<T: Clone> Shared<T> {
    /// The list or map itself; a copy, if something else has it, too.
    pub(crate) fn into_inner(self) -> T {
        Arc::unwrap_or_clone(self.0)
    }

    /// The list or map to change, which first becomes a copy if something else has it, too.
    pub(crate) fn make_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> From<T> for Shared<T> {
    fn from(x: T) -> Self {
        Shared(Arc::new(x))
    }
}

impl<A, T: FromIterator<A>> FromIterator<A> for Shared<T> {
    fn from_iter<I: IntoIterator<Item = A>>(items: I) -> Self {
        Shared(Arc::new(items.into_iter().collect()))
    }
}

impl<'a, T> IntoIterator for &'a Shared<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&*self.0).into_iter()
    }
}

/// The slots of variables by name. Names are short and few, so they are hashed with FNV-1a
/// (deterministic, and several times cheaper than the default SipHash on a one-letter name).
pub(crate) type Slots = std::collections::HashMap<String, usize, BuildHasherDefault<NameHasher>>;

#[derive(Default)]
pub(crate) struct NameHasher(u64);

impl Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        let state = if self.0 == 0 { fnv::EMPTY } else { self.0 };
        self.0 = fnv::extend(state, bytes);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) fn err(message: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(format!("query: {message}"))
}

impl V {
    #[inline]
    pub(crate) fn from_value(value: &Value) -> V {
        match value {
            Value::Null => V::Null,
            Value::Bool(b) => V::Bool(*b),
            Value::Int(i) => V::Int(*i),
            Value::Float(x) => V::Float(*x),
            Value::Str(s) => V::Str(s.clone()),
            Value::List(items) => {
                poll_by(items.len() / 8);
                V::List(items.iter().map(V::from_value).collect())
            }
            Value::Map(map) => V::Map(
                map.iter()
                    .map(|(k, v)| (k.clone(), V::from_value(v)))
                    .collect(),
            ),
        }
    }

    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            V::Null => "null",
            V::Bool(_) => "boolean",
            V::Int(_) => "integer",
            V::Float(_) => "float",
            V::Str(_) => "string",
            V::List(_) => "list",
            V::Map(_) => "map",
            V::Node(_) => "node",
            V::Edge(..) => "relationship",
            V::Path(_) => "path",
        }
    }

    pub(crate) fn number(&self) -> Option<f64> {
        match self {
            V::Int(i) => Some(*i as f64),
            V::Float(x) => Some(*x),
            _ => None,
        }
    }

    /// How many polls it is worth to go through the value: a list may be long.
    pub(crate) fn polls(&self) -> usize {
        match self {
            V::List(items) => items.len() / 8,
            V::Path(path) => path.links.len() as usize / 8,
            _ => 0,
        }
    }

    /// Where the list or map is, if something else has it, too, and where in the trail there a list
    /// starts. (While that is so, nothing else is there.)
    pub(crate) fn shared_at(&self) -> Option<(usize, u32)> {
        match self {
            V::List(items) => items.shared_at(),
            V::Map(map) => map.shared_at().map(|at| (at, 0)),
            _ => None,
        }
    }

    /// The levels of lists and maps in the value. (A path is returned as a map with a list of its
    /// relationships.)
    pub(crate) fn depth(&self) -> usize {
        let deepest = match self {
            V::List(List::Items(items)) => items.iter().map(V::depth).max(),
            V::List(List::Trail(_)) => return 1,
            V::Map(map) => map.values().map(V::depth).max(),
            V::Path(_) => return 2,
            _ => return 0,
        };
        1 + deepest.unwrap_or(0)
    }

    /// The value as an element of a list or a map that a statement builds: an error if it would
    /// nest more than [`MAX_DEPTH`] levels deep. A statement could otherwise wrap a value once
    /// per clause (`WITH [x] AS x ...`) until the code that walks values runs out of stack.
    pub(crate) fn inner(self) -> Result<V> {
        if self.depth() < MAX_DEPTH {
            Ok(self)
        } else {
            Err(err(format!(
                "lists and maps may nest at most {MAX_DEPTH} levels deep"
            )))
        }
    }

    /// The value as an attribute value: `None` for a node, a relationship, a path or a list
    /// or map holding one (they cannot be stored).
    pub(crate) fn to_attr(&self) -> Option<Value> {
        Some(match self {
            V::Null => Value::Null,
            V::Bool(b) => Value::Bool(*b),
            V::Int(i) => Value::Int(*i),
            V::Float(x) => Value::Float(*x),
            V::Str(s) => Value::Str(s.clone()),
            V::List(items) => Value::from(
                items
                    .items()
                    .iter()
                    .map(V::to_attr)
                    .collect::<Option<Vec<Value>>>()?,
            ),
            V::Map(map) => Value::Map(Arc::new(
                map.iter()
                    .map(|(k, v)| Some((k.clone(), v.to_attr()?)))
                    .collect::<Option<Attrs>>()?,
            )),
            V::Node(_) | V::Edge(..) | V::Path(_) => return None,
        })
    }
}

/// `2^63` as a float: the floats whose integer part is an `i64` are exactly those in
/// `[-2^63, 2^63)`.
const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;

/// The integer part of `f` if it is an `i64`; `None` for NaN, infinities and values outside
/// `[-2^63, 2^63)`.
pub(crate) fn float_to_int(f: f64) -> Option<i64> {
    (-TWO_POW_63..TWO_POW_63)
        .contains(&f)
        .then(|| f.trunc() as i64)
}

/// The integer part of the decimal number `s`, computed on its digits, if it is an `i64`; `None`
/// also for text that is not a number. The syntax is that of `f64`: a sign, digits with a decimal
/// point among, before or after them, and an exponent.
pub(crate) fn decimal_to_int(s: &str) -> Option<i64> {
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let sign = |s: &'_ str| match s.as_bytes().first() {
        Some(b'-') => (true, 1),
        Some(b'+') => (false, 1),
        _ => (false, 0),
    };
    let (negative, skip) = sign(s);
    let s = &s[skip..];
    let (mantissa, exponent) = match s.split_once(['e', 'E']) {
        None => (s, 0),
        Some((mantissa, e)) => {
            let (down, skip) = sign(e);
            let e = &e[skip..];
            if e.is_empty() || !digits(e) {
                return None;
            }
            // Far outside the range of any mantissa, the value of the exponent does not matter.
            let e = e.parse::<i64>().unwrap_or(i64::MAX);
            (mantissa, if down { -e } else { e })
        }
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.len() + fraction.len() == 0 || !digits(whole) || !digits(fraction) {
        return None;
    }
    let all = || whole.bytes().chain(fraction.bytes());
    let Some(first) = all().position(|b| b != b'0') else {
        return Some(0);
    };
    // The digits from the first that is not 0 up to the decimal point, wherever the exponent
    // puts it.
    let count = (whole.len() as i64 - first as i64).saturating_add(exponent);
    if count > 19 {
        return None;
    }
    let taken = all().skip(first).chain(std::iter::repeat(b'0'));
    let magnitude = taken
        .take(count.max(0) as usize)
        .fold(0u64, |n, b| n * 10 + u64::from(b - b'0'));
    if negative {
        0i64.checked_sub_unsigned(magnitude)
    } else {
        i64::try_from(magnitude).ok()
    }
}

/// The sum of `values`, all numbers. Integers are added exactly (an i128 holds any realistic
/// number of i64 values), floats on their own, so that integer cancellation is never lost to
/// rounding.
pub(crate) fn sum(values: &[V]) -> Result<V> {
    let mut ints: i128 = 0;
    let mut floats = None;
    for v in values {
        match v {
            V::Int(i) => {
                let total = ints.checked_add(i128::from(*i));
                ints = total.ok_or_else(|| err("sum() overflows"))?;
            }
            V::Float(x) => floats = Some(floats.unwrap_or(0.0) + x),
            _ => unreachable!("numbers only"),
        }
    }
    match floats {
        Some(floats) => Ok(V::Float(ints as f64 + floats)),
        None => i64::try_from(ints)
            .map(V::Int)
            .map_err(|_| err("sum() overflows 64-bit integers")),
    }
}

/// The arithmetic mean of `values`, all numbers: the float nearest to the exact mean, whatever
/// their order and size. Infinities and NaN among them give what adding those gives. `None`
/// without values.
pub(crate) fn mean(values: &[V]) -> Option<f64> {
    // The sums of the integers m of the values m * 2^e, by e. An m has at most 64 bits, so an
    // i128 holds any realistic number of them.
    let mut sums: BTreeMap<i64, i128> = BTreeMap::new();
    let mut unbounded = None;
    for v in values {
        let (m, e) = match v {
            V::Int(i) => (*i, 0),
            V::Float(x) if x.is_finite() => scaled(*x),
            V::Float(x) => {
                unbounded = Some(unbounded.unwrap_or(0.0) + x);
                continue;
            }
            _ => unreachable!("numbers only"),
        };
        *sums.entry(e).or_default() += i128::from(m);
    }
    if values.is_empty() || unbounded.is_some() {
        return unbounded;
    }
    let least = sums.keys().next().copied().unwrap_or(0);
    let total = sums.iter().fold(BigInt::zero(), |total, (e, m)| {
        &total + &BigInt::from(*m).shl((e - least) as u64)
    });
    let count = BigInt::from(values.len());
    let (total, count) = if least < 0 {
        (total, count.shl(least.unsigned_abs()))
    } else {
        (total.shl(least as u64), count)
    };
    Rational::new(total, count).ok().map(|mean| mean.to_f64())
}

/// The standard deviation of numbers around their mean, the sum of the squares divided by one
/// less than their number for `freedom` 1 (a sample) and by their number for 0. Computed exactly
/// and rounded at the end, so that it does not depend on the order. 0 for fewer than two values,
/// NaN if one is not finite.
pub(crate) fn deviation(values: &[V], freedom: usize) -> f64 {
    // The sums of m and of both halves of m^2 for the values m * 2^e, by e, as in `mean`.
    let mut sums: BTreeMap<i64, (i128, u128, u128)> = BTreeMap::new();
    for v in values {
        let (m, e) = match v {
            V::Int(i) => (*i, 0),
            V::Float(x) if x.is_finite() => scaled(*x),
            V::Float(_) => return f64::NAN,
            _ => unreachable!("numbers only"),
        };
        let square = u128::from(m.unsigned_abs()).pow(2);
        let (sum, high, low) = sums.entry(e).or_default();
        *sum += i128::from(m);
        *high += square >> 64;
        *low += square & u128::from(u64::MAX);
    }
    if values.len() < 2 {
        return 0.0;
    }
    let least = sums.keys().next().copied().unwrap_or(0);
    let (mut sum, mut squares) = (BigInt::zero(), BigInt::zero());
    for (e, (m, high, low)) in &sums {
        let e = (e - least) as u64;
        sum = &sum + &BigInt::from(*m).shl(e);
        let square = &BigInt::from(*high).shl(64) + &BigInt::from(*low);
        squares = &squares + &square.shl(2 * e);
    }
    // n * sum(x^2) - sum(x)^2 over n * (n - freedom), times 2^(2 * least).
    let count = BigInt::from(values.len());
    let above = &(&count * &squares) - &(&sum * &sum);
    let below = &count * &BigInt::from(values.len() - freedom);
    if above.is_zero() {
        return 0.0;
    }
    // An even power of two keeps the quotient close to 1, whatever the values are.
    let half = (above.bits() as i64 - below.bits() as i64).div_euclid(2);
    let shift = 2 * half.unsigned_abs();
    let quotient = if half < 0 {
        ratio_to_f64(&above.shl(shift), &below)
    } else {
        ratio_to_f64(&above, &below.shl(shift))
    };
    let estimate = times_pow2(quotient.sqrt(), half + least);
    // At the boundary above a finite nonnegative float m * 2^e, the midpoint is
    // (2m + 1) * 2^(e - 1), including subnormals and the boundary to overflow.
    let rounds_up = |bits: u64| {
        let exponent = (bits >> 52) as i64;
        let m = (bits & ((1 << 52) - 1)) | (u64::from(exponent != 0) << 52);
        let square = &below * &BigInt::from(u128::from(2 * m + 1).pow(2));
        let shift = 2 * (exponent.max(1) - 1076 - least);
        let order = if shift < 0 {
            above.shl(shift.unsigned_abs()).cmp(&square)
        } else {
            above.cmp(&square.shl(shift as u64))
        };
        order.is_gt() || (order.is_eq() && bits & 1 != 0)
    };
    let mut bits = estimate.to_bits();
    while bits > 0 && !rounds_up(bits - 1) {
        bits -= 1;
    }
    while bits < f64::INFINITY.to_bits() && rounds_up(bits) {
        bits += 1;
    }
    f64::from_bits(bits)
}

/// Integer and fractional parts of p * count. The product needs at most 53 + 64 bits.
pub(super) fn position(p: f64, count: usize) -> Result<(usize, Rational)> {
    let (m, e) = scaled(p);
    let product = m as u128 * count as u128;
    let shift = e.unsigned_abs();
    let whole = product.checked_shr(shift as u32).unwrap_or(0);
    let rest = product - whole.checked_shl(shift as u32).unwrap_or(0);
    Ok((
        whole as usize,
        Rational::new(rest, BigInt::one().shl(shift))?,
    ))
}

pub(super) fn interpolate(low: &V, high: &V, part: Rational) -> f64 {
    let exact = |x: &V| match x {
        V::Int(i) => Some(Rational::from(*i)),
        V::Float(f) => Rational::from_f64(*f),
        _ => unreachable!("numbers only"),
    };
    match (exact(low), exact(high)) {
        (Some(a), Some(b)) => (&a + &((&b - &a) * part)).to_f64(),
        _ => low.number().unwrap_or(f64::NAN) + high.number().unwrap_or(f64::NAN),
    }
}

/// A finite float as `m * 2^e`, with an odd `m` or 0.
fn scaled(x: f64) -> (i64, i64) {
    let bits = x.to_bits();
    let (exponent, fraction) = ((bits >> 52) & 0x7ff, bits & ((1 << 52) - 1));
    let (m, e) = match exponent {
        0 => (fraction, -1074),
        _ => (fraction | 1 << 52, exponent as i64 - 1075),
    };
    if m == 0 {
        return (0, 0);
    }
    let zeros = m.trailing_zeros();
    let m = (m >> zeros) as i64;
    (if x < 0.0 { -m } else { m }, e + i64::from(zeros))
}

/// Exact order of an integer and a float (NaN after every number).
fn cmp_int_float(i: i64, f: f64) -> Ordering {
    if f.is_nan() {
        return Ordering::Less;
    }
    if f >= TWO_POW_63 {
        return Ordering::Less;
    }
    if f < -TWO_POW_63 {
        return Ordering::Greater;
    }
    // Exact: `f` lies in [-2^63, 2^63), so its integer part is an i64.
    let t = f.trunc();
    match i.cmp(&(t as i64)) {
        Ordering::Equal if f > t => Ordering::Less,
        Ordering::Equal if f < t => Ordering::Greater,
        other => other,
    }
}

fn cmp_numbers(a: &V, b: &V) -> Ordering {
    match (a, b) {
        (V::Int(x), V::Int(y)) => x.cmp(y),
        (V::Int(x), V::Float(y)) => cmp_int_float(*x, *y),
        (V::Float(x), V::Int(y)) => cmp_int_float(*y, *x).reverse(),
        (V::Float(x), V::Float(y)) => match (x.is_nan(), y.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => x.partial_cmp(y).expect("numbers without NaN compare"),
        },
        _ => unreachable!("numbers only"),
    }
}

pub(super) fn cmp_lists<T>(x: &[T], y: &[T], compare: impl Fn(&T, &T) -> Ordering) -> Ordering {
    x.iter()
        .zip(y)
        .map(|(a, b)| compare(a, b))
        .find(|o| o.is_ne())
        .unwrap_or_else(|| x.len().cmp(&y.len()))
}

fn cmp_maps<T>(
    x: &BTreeMap<Arc<str>, T>,
    y: &BTreeMap<Arc<str>, T>,
    compare: impl Fn(&T, &T) -> Ordering,
) -> Ordering {
    x.iter()
        .zip(y)
        .map(|((kx, vx), (ky, vy))| kx.cmp(ky).then_with(|| compare(vx, vy)))
        .find(|o| o.is_ne())
        .unwrap_or_else(|| x.len().cmp(&y.len()))
}

/// The total order of `ORDER BY`, `min`, `max`, grouping and `DISTINCT`: maps, nodes,
/// relationships, lists, paths, strings, booleans, numbers, then null; numbers by value (`1 = 1.0`),
/// nodes by `nodes` (the ID order of the view), relationships by their ends, paths by their nodes and
/// relationships in turn.
pub(crate) fn cmp_with(a: &V, b: &V, nodes: &impl Fn(u32, u32) -> Ordering) -> Ordering {
    fn rank(v: &V) -> u8 {
        match v {
            V::Map(_) => 0,
            V::Node(_) => 1,
            V::Edge(..) => 2,
            V::List(_) => 3,
            V::Path(_) => 4,
            V::Str(_) => 5,
            V::Bool(_) => 6,
            V::Int(_) | V::Float(_) => 7,
            V::Null => 8,
        }
    }
    match (a, b) {
        (V::Map(x), V::Map(y)) => cmp_maps(x, y, |a, b| cmp_with(a, b, nodes)),
        (V::Node(x), V::Node(y)) => nodes(*x, *y),
        (V::Edge(a1, b1), V::Edge(a2, b2)) => nodes(*a1, *a2).then_with(|| nodes(*b1, *b2)),
        (V::Path(x), V::Path(y)) => nodes(x.start, y.start).then_with(|| {
            x.links.cmp_by(&y.links, |a, b| {
                let edges = nodes(a.edge.0, b.edge.0).then_with(|| nodes(a.edge.1, b.edge.1));
                edges.then_with(|| nodes(a.node, b.node))
            })
        }),
        (V::List(x), V::List(y)) => x.cmp_by(y, |a, b| cmp_with(a, b, nodes)),
        (V::Str(x), V::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (V::Bool(x), V::Bool(y)) => x.cmp(y),
        (V::Int(_) | V::Float(_), V::Int(_) | V::Float(_)) => cmp_numbers(a, b),
        _ => rank(a).cmp(&rank(b)),
    }
}

/// The place of the type of an attribute value in the order of [`cmp_with`].
fn stored_rank(v: &Value) -> u8 {
    match v {
        Value::Map(_) => 0,
        Value::List(_) => 1,
        Value::Str(_) => 2,
        Value::Bool(_) => 3,
        Value::Int(_) | Value::Float(_) => 4,
        Value::Null => 5,
    }
}

/// Whether the values are of the same type, a number being an integer or a float.
pub(crate) fn same_type(a: &Value, b: &Value) -> bool {
    stored_rank(a) == stored_rank(b)
}

/// The order of [`cmp_total`] for attribute values.
pub(crate) fn cmp_values(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
            cmp_numbers(&V::from_value(a), &V::from_value(b))
        }
        (Value::List(x), Value::List(y)) => cmp_lists(x, y, cmp_values),
        (Value::Map(x), Value::Map(y)) => cmp_maps(x, y, cmp_values),
        _ => stored_rank(a).cmp(&stored_rank(b)),
    }
}

/// A number that never decreases in the order of [`cmp_values`], so that values with different
/// ones compare like them: the type, and the first bytes of a string or a number as a float.
pub(crate) fn value_prefix(v: &Value) -> u64 {
    let float = |x: f64| -> u64 {
        if x.is_nan() {
            return u64::MAX >> 3;
        }
        // The bits of floats are in the order of their magnitude (-0.0 counts as 0.0).
        let bits = (x + 0.0).to_bits();
        (if x < 0.0 { !bits } else { bits | 1 << 63 }) >> 3
    };
    let within = match v {
        Value::Str(s) => {
            let mut first = [0; 8];
            let n = s.len().min(7);
            first[1..=n].copy_from_slice(&s.as_bytes()[..n]);
            u64::from_be_bytes(first)
        }
        Value::Bool(b) => u64::from(*b),
        Value::Int(i) => float(*i as f64),
        Value::Float(x) => float(*x),
        Value::Null | Value::List(_) | Value::Map(_) => 0,
    };
    u64::from(stored_rank(v)) << 61 | within
}

/// [`cmp_with`] ordering nodes by their numbers: a consistent order for grouping and `DISTINCT`
/// (the ID order on a snapshot, whose nodes are numbered in ID order).
pub(crate) fn cmp_total(a: &V, b: &V) -> Ordering {
    cmp_with(a, b, &|x: u32, y: u32| x.cmp(&y))
}

/// A row or a key ordered by [`cmp_total`], for grouping and `DISTINCT`.
pub(crate) struct Key(pub(crate) Vec<V>);

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        for (a, b) in self.0.iter().zip(&other.0) {
            let o = cmp_total(a, b);
            if o != Ordering::Equal {
                return o;
            }
        }
        self.0.len().cmp(&other.0.len())
    }
}

/// Cypher equality: `None` (null) if either side is null or a list comparison meets one.
pub(crate) fn equal(a: &V, b: &V) -> Option<bool> {
    match (a, b) {
        (V::Null, _) | (_, V::Null) => None,
        (V::Int(_) | V::Float(_), V::Int(_) | V::Float(_)) => {
            if matches!(a, V::Float(x) if x.is_nan()) || matches!(b, V::Float(x) if x.is_nan()) {
                Some(false)
            } else {
                Some(cmp_numbers(a, b) == Ordering::Equal)
            }
        }
        (V::Bool(x), V::Bool(y)) => Some(x == y),
        (V::Str(x), V::Str(y)) => Some(x == y),
        (V::Node(x), V::Node(y)) => Some(x == y),
        (V::Edge(a1, b1), V::Edge(a2, b2)) => Some((a1, b1) == (a2, b2)),
        (V::Path(x), V::Path(y)) => Some(x == y),
        (V::List(List::Trail(x)), V::List(List::Trail(y))) => Some(x == y),
        (V::List(x), V::List(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            let mut unknown = false;
            for (p, q) in x.items().iter().zip(&*y.items()) {
                match equal(p, q) {
                    Some(false) => return Some(false),
                    None => unknown = true,
                    Some(true) => {}
                }
            }
            if unknown { None } else { Some(true) }
        }
        (V::Map(x), V::Map(y)) => {
            if x.len() != y.len() || x.keys().ne(y.keys()) {
                return Some(false);
            }
            let mut unknown = false;
            for (p, q) in x.values().zip(y.values()) {
                match equal(p, q) {
                    Some(false) => return Some(false),
                    None => unknown = true,
                    Some(true) => {}
                }
            }
            if unknown { None } else { Some(true) }
        }
        _ => Some(false),
    }
}

/// The outcome of comparing two values with `<`, `<=`, `>` or `>=` (null aside).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    /// The values are ordered this way.
    Is(Ordering),
    /// Numbers that are not ordered, because one is NaN: every inequality is false.
    Unordered,
}

/// Ordering comparison of `<`, `<=`, `>` and `>=`: `None` (null) for null operands and values
/// of incomparable types; `Unordered` for numbers when one is NaN. Lists compare element by
/// element: the first pair that is not equal decides, a pair that cannot be compared makes the
/// result null, and after an equal prefix the shorter list is smaller (unlike the total order of
/// `ORDER BY`, where null sorts last and NaN after every number).
fn compare(a: &V, b: &V) -> Option<Order> {
    match (a, b) {
        (V::Int(_) | V::Float(_), V::Int(_) | V::Float(_)) => {
            if matches!(a, V::Float(x) if x.is_nan()) || matches!(b, V::Float(x) if x.is_nan()) {
                Some(Order::Unordered)
            } else {
                Some(Order::Is(cmp_numbers(a, b)))
            }
        }
        (V::Str(x), V::Str(y)) => Some(Order::Is(x.as_bytes().cmp(y.as_bytes()))),
        (V::Bool(x), V::Bool(y)) => Some(Order::Is(x.cmp(y))),
        (V::List(x), V::List(y)) => {
            for (p, q) in x.items().iter().zip(&*y.items()) {
                match compare(p, q)? {
                    Order::Is(Ordering::Equal) => {}
                    decided => return Some(decided),
                }
            }
            Some(Order::Is(x.len().cmp(&y.len())))
        }
        _ => None,
    }
}

/// `a op b` for a comparison `op`, null (`None`) if it is undecided.
pub(crate) fn related(op: BinOp, a: &V, b: &V) -> Option<bool> {
    match op {
        BinOp::Eq => equal(a, b),
        BinOp::Ne => equal(a, b).map(|e| !e),
        _ => compare(a, b).map(|o| match o {
            Order::Unordered => false,
            Order::Is(o) => match op {
                BinOp::Lt => o == Ordering::Less,
                BinOp::Le => o != Ordering::Greater,
                BinOp::Gt => o == Ordering::Greater,
                _ => o != Ordering::Less,
            },
        }),
    }
}

#[inline]
pub(crate) fn truth(v: &V, what: &str) -> Result<Option<bool>> {
    match v {
        V::Bool(b) => Ok(Some(*b)),
        V::Null => Ok(None),
        other => Err(err(format!(
            "{what} needs a boolean, got a {}",
            other.type_name()
        ))),
    }
}

#[inline]
pub(crate) fn bool_or_null(b: Option<bool>) -> V {
    b.map_or(V::Null, V::Bool)
}

/// Whether a node with `attrs` has `label` (as [`labels`] lists them), without allocating.
pub(crate) fn has_label(attrs: Option<&Attrs>, label: &str) -> bool {
    let Some(m) = attrs else { return false };
    if matches!(m.get("label"), Some(Value::Str(s)) if &**s == label) {
        return true;
    }
    matches!(m.get("labels"), Some(Value::List(items))
        if items.iter().any(|x| matches!(x, Value::Str(s) if &**s == label)))
}

/// The labels of a node with attributes `attrs`: its `label` attribute if it is a string, then
/// the strings of its `labels` list attribute, each once.
pub(crate) fn labels(attrs: Option<&Attrs>) -> Vec<Arc<str>> {
    let get = |key| attrs.and_then(|m| m.get(key));
    node_labels(get("label"), get("labels"))
}

pub(crate) fn attrs_map(attrs: Option<&Attrs>) -> V {
    let entries = attrs.into_iter().flatten();
    V::Map(
        entries
            .map(|(k, v)| (k.clone(), V::from_value(v)))
            .collect(),
    )
}

/// Whether `x op ...` has the value `x` whatever comes after: `false AND ...`, `true OR ...`. An
/// error if a logical operator cannot take `x`.
pub(crate) fn decides(op: BinOp, x: &V) -> Result<bool> {
    Ok(match op {
        BinOp::And => truth(x, "AND")? == Some(false),
        BinOp::Or => truth(x, "OR")? == Some(true),
        BinOp::Xor => {
            truth(x, "XOR")?;
            false
        }
        _ => false,
    })
}

/// `x op y`.
#[inline(never)]
pub(crate) fn combined(op: BinOp, x: V, y: V) -> Result<V> {
    match op {
        // Three-valued logic: null is undecided.
        BinOp::And => {
            let (x, y) = (truth(&x, "AND")?, truth(&y, "AND")?);
            Ok(bool_or_null(match (x, y) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }))
        }
        BinOp::Or => {
            let (x, y) = (truth(&x, "OR")?, truth(&y, "OR")?);
            Ok(bool_or_null(match (x, y) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            }))
        }
        BinOp::Xor => {
            let (x, y) = (truth(&x, "XOR")?, truth(&y, "XOR")?);
            Ok(bool_or_null(x.zip(y).map(|(p, q)| p != q)))
        }
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            Ok(bool_or_null(related(op, &x, &y)))
        }
        BinOp::In(_) => among(&x, &y),
        BinOp::StartsWith | BinOp::EndsWith | BinOp::Contains => match (x, y) {
            (V::Str(x), V::Str(y)) => Ok(V::Bool(match op {
                BinOp::StartsWith => x.starts_with(&*y),
                BinOp::EndsWith => x.ends_with(&*y),
                _ => x.contains(&*y),
            })),
            _ => Ok(V::Null),
        },
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
            arithmetic(op, x, y)
        }
    }
}

/// `x IN list`.
pub(crate) fn among(x: &V, list: &V) -> Result<V> {
    match list {
        V::Null => Ok(V::Null),
        V::List(items) => {
            poll_by(items.len() / 8);
            Ok(bool_or_null(contains(x, &items.items())))
        }
        other => Err(err(format!("IN needs a list, got a {}", other.type_name()))),
    }
}

/// `-x`.
pub(crate) fn negated(x: &V) -> Result<V> {
    match x {
        V::Null => Ok(V::Null),
        V::Int(i) => Ok(V::Int(
            i.checked_neg().ok_or_else(|| err("integer overflow"))?,
        )),
        V::Float(f) => Ok(V::Float(-f)),
        other => Err(err(format!("cannot negate a {}", other.type_name()))),
    }
}

fn arithmetic(op: BinOp, a: V, b: V) -> Result<V> {
    let overflow = || err("integer overflow");
    Ok(match (op, a, b) {
        (_, V::Null, _) | (_, _, V::Null) => V::Null,
        (BinOp::Add, V::List(mut x), V::List(y)) => {
            x.make_mut().extend(y.into_items().into_inner());
            V::List(x)
        }
        (BinOp::Add, V::List(mut x), y) => {
            x.make_mut().push(y.inner()?);
            V::List(x)
        }
        (BinOp::Add, x, V::List(mut y)) => {
            y.make_mut().insert(0, x.inner()?);
            V::List(y)
        }
        (BinOp::Add, V::Str(x), V::Str(y)) => V::Str(format!("{x}{y}").into()),
        (BinOp::Add, V::Str(x), y @ (V::Int(_) | V::Float(_) | V::Bool(_))) => {
            V::Str(format!("{x}{}", scalar_text(&y)).into())
        }
        (BinOp::Add, x @ (V::Int(_) | V::Float(_) | V::Bool(_)), V::Str(y)) => {
            V::Str(format!("{}{y}", scalar_text(&x)).into())
        }
        (BinOp::Pow, V::Int(x), V::Int(y)) => V::Float(pow(x as f64, y as f64)),
        (op, V::Int(x), V::Int(y)) => V::Int(match op {
            BinOp::Add => x.checked_add(y).ok_or_else(overflow)?,
            BinOp::Sub => x.checked_sub(y).ok_or_else(overflow)?,
            BinOp::Mul => x.checked_mul(y).ok_or_else(overflow)?,
            BinOp::Div if y == 0 => return Err(err("division by zero")),
            BinOp::Div => x.checked_div(y).ok_or_else(overflow)?,
            BinOp::Mod if y == 0 => return Err(err("division by zero")),
            // MIN / -1 overflows, but its remainder is exactly zero.
            _ => x.wrapping_rem(y),
        }),
        (op, x, y) => match (x.number(), y.number()) {
            (Some(p), Some(q)) => V::Float(match op {
                BinOp::Add => p + q,
                BinOp::Sub => p - q,
                BinOp::Mul => p * q,
                BinOp::Div => p / q,
                BinOp::Pow => pow(p, q),
                _ => p % q,
            }),
            _ => {
                return Err(err(format!(
                    "cannot apply {op:?} to a {} and a {}",
                    x.type_name(),
                    y.type_name()
                )));
            }
        },
    })
}

fn scalar_text(v: &V) -> String {
    match v {
        V::Int(i) => i.to_string(),
        V::Float(f) => format!("{f:?}"),
        V::Bool(b) => b.to_string(),
        _ => unreachable!("scalars only"),
    }
}
