//! Values of the Datalog language ([`Term`]) and the persistent dictionary that interns them.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::error::{Error, Result};
use crate::pvec::{CopyStats, PVec};

use super::tree::Tree;

/// A value of the Datalog language: a constant of a program, a value read from a snapshot or
/// one computed by a rule.
///
/// Equality is exact and typed, as for attribute values: `1`, `1.0` and `true` are three
/// different terms, floats compare by bit pattern. Terms are totally ordered (the order of
/// sorted relations): booleans (`false < true`), then numbers (integers and floats by value,
/// an integer before a float of the same value, NaNs after every other number), strings (by
/// UTF-8 bytes), lists and maps (attribute values; lexicographic).
#[derive(Clone)]
pub enum Term {
    /// A boolean.
    Bool(bool),
    /// An integer: wide enough for every edge weight (`0..=2^64 - 1`) and every integer
    /// attribute (`-2^63..2^63`); arithmetic is checked in this range.
    Int(i128),
    /// A 64-bit float.
    Float(f64),
    /// A string (node IDs, keys, labels, IRIs).
    Str(Arc<str>),
    /// A list attribute value.
    List(Arc<[Value]>),
    /// A map attribute value.
    Map(Arc<Attrs>),
}

impl Term {
    /// The term for an attribute value (`None` for `Value::Null`, which no attribute holds).
    pub fn from_value(value: &Value) -> Option<Term> {
        Some(match value {
            Value::Null => return None,
            Value::Bool(b) => Term::Bool(*b),
            Value::Int(i) => Term::Int(i128::from(*i)),
            Value::Float(x) => Term::Float(*x),
            Value::Str(s) => Term::Str(s.clone()),
            Value::List(items) => Term::List(items.clone()),
            Value::Map(map) => Term::Map(map.clone()),
        })
    }

    /// The attribute value of this term; `None` for an integer outside 64 bits.
    pub fn to_value(&self) -> Option<Value> {
        Some(match self {
            Term::Bool(b) => Value::Bool(*b),
            Term::Int(i) => Value::Int(i64::try_from(*i).ok()?),
            Term::Float(x) => Value::Float(*x),
            Term::Str(s) => Value::Str(s.clone()),
            Term::List(items) => Value::List(items.clone()),
            Term::Map(map) => Value::Map(map.clone()),
        })
    }

    /// The string, if this is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Term::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The integer, if this is one.
    pub fn as_int(&self) -> Option<i128> {
        match self {
            Term::Int(i) => Some(*i),
            _ => None,
        }
    }

    fn kind_rank(&self) -> u8 {
        match self {
            Term::Bool(_) => 0,
            Term::Int(_) | Term::Float(_) => 1,
            Term::Str(_) => 2,
            Term::List(_) => 3,
            Term::Map(_) => 4,
        }
    }

    /// The order of comparison literals (`<`, `<=`, `>`, `>=`): numbers by exact value
    /// (`None` if either is NaN), strings by UTF-8 bytes, booleans `false < true`; `None` for
    /// any other pair (different kinds, lists, maps).
    pub(crate) fn compare(&self, other: &Term) -> Option<Ordering> {
        match (self, other) {
            (Term::Int(a), Term::Int(b)) => Some(a.cmp(b)),
            (Term::Float(a), Term::Float(b)) => a.partial_cmp(b),
            (Term::Int(a), Term::Float(b)) => (!b.is_nan()).then(|| int_float(*a, *b)),
            (Term::Float(a), Term::Int(b)) => (!a.is_nan()).then(|| int_float(*b, *a).reverse()),
            (Term::Str(a), Term::Str(b)) => Some(a.as_bytes().cmp(b.as_bytes())),
            (Term::Bool(a), Term::Bool(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

/// Exact comparison of an integer with a non-NaN float.
fn int_float(i: i128, f: f64) -> Ordering {
    if f == f64::INFINITY {
        return Ordering::Less;
    }
    if f == f64::NEG_INFINITY {
        return Ordering::Greater;
    }
    // 2^127 is exactly representable; every finite float below it in magnitude truncates to an
    // integer that fits in i128, and the fractional part is exact.
    const LIMIT: f64 = 170_141_183_460_469_231_731_687_303_715_884_105_728.0;
    if f >= LIMIT {
        return Ordering::Less;
    }
    if f < -LIMIT {
        return Ordering::Greater;
    }
    let t = f.trunc();
    match i.cmp(&(t as i128)) {
        Ordering::Equal => 0.0f64.partial_cmp(&(f - t)).unwrap_or(Ordering::Equal),
        other => other,
    }
}

/// The total order of terms (see [`Term`]): numbers by value, an integer before an equal float,
/// floats otherwise by `total_cmp` (NaNs sort after every other number, negative NaNs first).
fn cmp_numbers(a: &Term, b: &Term) -> Ordering {
    match (a, b) {
        (Term::Int(x), Term::Int(y)) => x.cmp(y),
        (Term::Float(x), Term::Float(y)) => x.total_cmp(y),
        (Term::Int(x), Term::Float(y)) => int_float_total(*x, *y),
        (Term::Float(x), Term::Int(y)) => int_float_total(*y, *x).reverse(),
        _ => unreachable!("numbers only"),
    }
}

fn int_float_total(i: i128, f: f64) -> Ordering {
    if f.is_nan() {
        return if f.is_sign_negative() {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    match int_float(i, f) {
        Ordering::Equal => Ordering::Less,
        other => other,
    }
}

fn value_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Int(_) | Value::Float(_) => 2,
        Value::Str(_) => 3,
        Value::List(_) => 4,
        Value::Map(_) => 5,
    }
}

/// The same total order on attribute values (lists and maps are compared element by element).
fn cmp_values(a: &Value, b: &Value) -> Ordering {
    let num = |v: &Value| match v {
        Value::Int(i) => Term::Int(i128::from(*i)),
        Value::Float(x) => Term::Float(*x),
        _ => unreachable!("numbers only"),
    };
    match value_rank(a).cmp(&value_rank(b)) {
        Ordering::Equal => {}
        other => return other,
    }
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::List(x), Value::List(y)) => cmp_lists(x, y),
        (Value::Map(x), Value::Map(y)) => cmp_maps(x, y),
        _ => cmp_numbers(&num(a), &num(b)),
    }
}

fn cmp_lists(x: &[Value], y: &[Value]) -> Ordering {
    for (a, b) in x.iter().zip(y) {
        match cmp_values(a, b) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    x.len().cmp(&y.len())
}

fn cmp_maps(x: &Attrs, y: &Attrs) -> Ordering {
    for ((ka, va), (kb, vb)) in x.iter().zip(y) {
        match ka.as_bytes().cmp(kb.as_bytes()) {
            Ordering::Equal => {}
            other => return other,
        }
        match cmp_values(va, vb) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    x.len().cmp(&y.len())
}

impl Ord for Term {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.kind_rank().cmp(&other.kind_rank()) {
            Ordering::Equal => {}
            other => return other,
        }
        match (self, other) {
            (Term::Bool(a), Term::Bool(b)) => a.cmp(b),
            (Term::Str(a), Term::Str(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Term::List(a), Term::List(b)) => cmp_lists(a, b),
            (Term::Map(a), Term::Map(b)) => cmp_maps(a, b),
            _ => cmp_numbers(self, other),
        }
    }
}

impl PartialOrd for Term {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Term {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Term {}

/// Datalog literal syntax: `true`, `42`, `2.5` (floats keep a decimal point or exponent; NaN and
/// infinities print as `NaN`, `inf`, `-inf`), `"text"` (quoted, with `\\`, `\"`, `\n`, `\t`,
/// `\r` and `\uXXXX` escapes, so that a string prints as a constant the parser reads back), and
/// lists and maps as JSON-like text.
impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Term::Bool(b) => write!(f, "{b}"),
            Term::Int(i) => write!(f, "{i}"),
            Term::Float(x) => write!(f, "{x:?}"),
            Term::Str(s) => {
                f.write_str("\"")?;
                for c in s.chars() {
                    match c {
                        '\\' => f.write_str("\\\\")?,
                        '"' => f.write_str("\\\"")?,
                        '\n' => f.write_str("\\n")?,
                        '\t' => f.write_str("\\t")?,
                        '\r' => f.write_str("\\r")?,
                        c if c.is_control() => {
                            let code = u32::from(c);
                            if code > 0xFFFF {
                                write!(f, "\\U{code:08X}")?;
                            } else {
                                write!(f, "\\u{code:04X}")?;
                            }
                        }
                        c => write!(f, "{c}")?,
                    }
                }
                f.write_str("\"")
            }
            Term::List(items) => write!(f, "{}", Value::List(items.clone())),
            Term::Map(map) => write!(f, "{}", Value::Map(map.clone())),
        }
    }
}

impl fmt::Debug for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<bool> for Term {
    fn from(b: bool) -> Self {
        Term::Bool(b)
    }
}

impl From<i64> for Term {
    fn from(i: i64) -> Self {
        Term::Int(i128::from(i))
    }
}

impl From<i32> for Term {
    fn from(i: i32) -> Self {
        Term::Int(i128::from(i))
    }
}

impl From<u64> for Term {
    fn from(i: u64) -> Self {
        Term::Int(i128::from(i))
    }
}

impl From<i128> for Term {
    fn from(i: i128) -> Self {
        Term::Int(i)
    }
}

impl From<f64> for Term {
    fn from(x: f64) -> Self {
        Term::Float(x)
    }
}

impl From<&str> for Term {
    fn from(s: &str) -> Self {
        Term::Str(s.into())
    }
}

impl From<String> for Term {
    fn from(s: String) -> Self {
        Term::Str(s.into())
    }
}

impl From<Arc<str>> for Term {
    fn from(s: Arc<str>) -> Self {
        Term::Str(s)
    }
}

/// 64-bit FNV-1a over a canonical encoding of a term, finished with a SplitMix64 mix: equal terms
/// hash equally, independently of the process, the platform and the order values were seen in.
struct Hasher(u64);

impl Hasher {
    fn bytes(&mut self, data: &[u8]) {
        for &b in data {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn tag(&mut self, t: u8) {
        self.bytes(&[t]);
    }

    fn len(&mut self, n: usize) {
        self.bytes(&(n as u64).to_le_bytes());
    }

    fn value(&mut self, v: &Value) {
        match v {
            Value::Null => self.tag(0),
            Value::Bool(b) => self.bytes(&[1, u8::from(*b)]),
            Value::Int(i) => {
                self.tag(2);
                self.bytes(&i.to_le_bytes());
            }
            Value::Float(x) => {
                self.tag(3);
                self.bytes(&x.to_bits().to_le_bytes());
            }
            Value::Str(s) => {
                self.tag(4);
                self.len(s.len());
                self.bytes(s.as_bytes());
            }
            Value::List(items) => {
                self.tag(5);
                self.len(items.len());
                for item in items.iter() {
                    self.value(item);
                }
            }
            Value::Map(map) => {
                self.tag(6);
                self.len(map.len());
                for (k, item) in map.iter() {
                    self.len(k.len());
                    self.bytes(k.as_bytes());
                    self.value(item);
                }
            }
        }
    }

    fn finish(self) -> u64 {
        let mut z = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

fn hash(t: &Term) -> u64 {
    let mut h = Hasher(0xcbf2_9ce4_8422_2325);
    match t {
        Term::Bool(b) => h.bytes(&[10, u8::from(*b)]),
        Term::Int(i) => {
            h.tag(11);
            h.bytes(&i.to_le_bytes());
        }
        Term::Float(x) => {
            h.tag(12);
            h.bytes(&x.to_bits().to_le_bytes());
        }
        Term::Str(s) => {
            h.tag(13);
            h.bytes(s.as_bytes());
        }
        Term::List(items) => h.value(&Value::List(items.clone())),
        Term::Map(map) => h.value(&Value::Map(map.clone())),
    }
    h.finish()
}

/// An interned term.
pub(crate) type Id = u32;

/// The ID no term receives: marks an aggregate whose value is undefined.
pub(crate) const UNDEFINED: Id = u32::MAX;

/// Interned terms of one version: dense IDs in the order the terms were first seen, in a
/// persistent vector, and a persistent index from term hashes to IDs. Versions share both, so a
/// version that sees new terms copies only the paths it extends. IDs are assigned
/// deterministically from the sequence of evaluations an index went through; they never leave
/// the index.
#[derive(Clone)]
pub(crate) struct Dict {
    terms: PVec<Option<Term>>,
    /// `[hash >> 32, hash as u32, id]`.
    index: Tree<()>,
}

impl Dict {
    pub(crate) fn new() -> Self {
        Dict {
            terms: PVec::new(),
            index: Tree::new(3),
        }
    }

    /// The term of an interned ID.
    pub(crate) fn term(&self, id: Id) -> &Term {
        self.terms
            .get(id as usize)
            .and_then(Option::as_ref)
            .expect("interned term")
    }

    /// The ID of `t`, if interned.
    pub(crate) fn lookup(&self, t: &Term) -> Option<Id> {
        let h = hash(t);
        let mut found = None;
        self.index.scan(&[(h >> 32) as u32, h as u32], &mut |k, _| {
            if self.term(k[2]) == t {
                found = Some(k[2]);
                false
            } else {
                true
            }
        });
        found
    }

    /// The ID of `t`, interning it if needed. `copies` counts copied or new storage nodes.
    pub(crate) fn intern(&mut self, t: Term, copies: &mut u64) -> Result<Id> {
        if let Some(id) = self.lookup(&t) {
            return Ok(id);
        }
        let id = self.terms.len();
        if id >= UNDEFINED as usize {
            return Err(Error::LimitExceeded(
                "a Datalog index holds at most 4294967295 distinct values".into(),
            ));
        }
        let h = hash(&t);
        let mut cs = CopyStats::default();
        self.terms.set(id, Some(t), &mut cs);
        *copies += cs.copied + cs.created;
        self.index
            .insert(&[(h >> 32) as u32, h as u32, id as u32], (), copies);
        Ok(id as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_total_order_is_consistent_with_exact_equality() {
        let nan = f64::NAN;
        let terms = [
            Term::Bool(false),
            Term::Bool(true),
            Term::Float(-nan),
            Term::Float(f64::NEG_INFINITY),
            Term::Int(-(1i128 << 100)),
            Term::Float(-1.5),
            Term::Int(-1),
            Term::Float(-1.0),
            Term::Int(0),
            Term::Float(-0.0),
            Term::Float(0.0),
            Term::Float(0.5),
            Term::Int(1),
            Term::Float(1.0),
            Term::Int(u64::MAX.into()),
            Term::Float(1e300),
            Term::Float(f64::INFINITY),
            Term::Float(nan),
            Term::from(""),
            Term::from("a"),
            Term::from("b"),
            Term::List(vec![Value::Int(1)].into()),
            Term::List(vec![Value::Int(1), Value::Null].into()),
            Term::List(vec![Value::Float(1.0)].into()),
            Term::Map(Arc::new(Attrs::new())),
        ];
        for (i, a) in terms.iter().enumerate() {
            for (j, b) in terms.iter().enumerate() {
                assert_eq!(a.cmp(b), i.cmp(&j), "{a} vs {b}");
                assert_eq!(a == b, i == j);
                assert_eq!(hash(a) == hash(b), i == j);
            }
        }
    }

    #[test]
    fn comparisons_follow_numeric_and_string_order() {
        assert_eq!(
            Term::Int(1).compare(&Term::Float(1.0)),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Term::Int(2).compare(&Term::Float(1.5)),
            Some(Ordering::Greater)
        );
        assert_eq!(Term::Float(f64::NAN).compare(&Term::Int(1)), None);
        assert_eq!(
            Term::from("b").compare(&Term::from("ab")),
            Some(Ordering::Greater)
        );
        assert_eq!(Term::from("1").compare(&Term::Int(1)), None);
        assert_eq!(
            Term::Int(9_007_199_254_740_993).compare(&Term::Float(9_007_199_254_740_992.0)),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn interning_is_persistent() {
        let mut d = Dict::new();
        let mut copies = 0;
        let a = d.intern(Term::from("a"), &mut copies).unwrap();
        let one = d.intern(Term::Int(1), &mut copies).unwrap();
        assert_eq!((a, one), (0, 1));
        let snapshot = d.clone();
        let x = d.intern(Term::Float(1.0), &mut copies).unwrap();
        assert_eq!(x, 2);
        assert_eq!(d.intern(Term::from("a"), &mut copies).unwrap(), 0);
        assert_eq!(snapshot.lookup(&Term::Float(1.0)), None);
        assert_eq!(d.lookup(&Term::Float(1.0)), Some(2));
        assert_eq!(d.term(1), &Term::Int(1));
    }
}
