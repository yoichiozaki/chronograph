//! Values of the Datalog language ([`Term`]) and the persistent dictionary that interns them.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::cancel;
use crate::fnv;
use crate::pvec::{CopyStats, PVec};

use super::tree::Tree;

/// A value of the Datalog language: a constant of a program, a value read from a snapshot or
/// one computed by a rule.
///
/// Equality is exact and typed, as for attribute values: `1`, `1.0` and `true` are three
/// different terms, floats compare by bit pattern. Terms are totally ordered (the order of
/// sorted relations): booleans (`false < true`), then numbers (integers and floats by value,
/// an integer before a float of the same value, NaNs after every other number, those with a
/// negative sign first), strings (by UTF-8 bytes), lists and maps (attribute values; lexicographic).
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
/// NaNs after every other number, floats otherwise by `total_cmp` (so negative NaNs come before
/// positive ones).
fn cmp_numbers(a: &Term, b: &Term) -> Ordering {
    match (a, b) {
        (Term::Int(x), Term::Int(y)) => x.cmp(y),
        (Term::Float(x), Term::Float(y)) => {
            x.is_nan().cmp(&y.is_nan()).then_with(|| x.total_cmp(y))
        }
        (Term::Int(x), Term::Float(y)) => int_float_total(*x, *y),
        (Term::Float(x), Term::Int(y)) => int_float_total(*y, *x).reverse(),
        _ => unreachable!("numbers only"),
    }
}

fn int_float_total(i: i128, f: f64) -> Ordering {
    if f.is_nan() {
        return Ordering::Less;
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
    fn new() -> Self {
        Hasher(fnv::EMPTY)
    }

    fn bytes(&mut self, data: &[u8]) {
        self.0 = fnv::extend(self.0, data);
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

fn hash_str(s: &str) -> u64 {
    let mut h = Hasher::new();
    h.tag(13);
    h.bytes(s.as_bytes());
    h.finish()
}

impl std::hash::Hash for Term {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(hash(self));
    }
}

fn hash(t: &Term) -> u64 {
    let mut h = Hasher::new();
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
        Term::Str(s) => return hash_str(s),
        Term::List(items) => h.value(&Value::List(items.clone())),
        Term::Map(map) => h.value(&Value::Map(map.clone())),
    }
    h.finish()
}

/// An interned term.
pub(crate) type Id = u32;

/// The ID no term receives: marks an aggregate whose value is undefined.
pub(crate) const UNDEFINED: Id = u32::MAX;

/// Every ID is taken.
#[derive(Debug)]
pub(crate) struct Full;

/// The terms of one version, interned: the constants of the program and the values of the stored
/// facts, in a persistent vector with a persistent index from term hashes to IDs. Versions share
/// both, so a version that sees new terms copies only the paths it extends.
///
/// An evaluation also interns the values it computes on the way. When it is done,
/// [`Dict::settle_all`] or [`Dict::settle`] drops every term that no fact holds, so that an index
/// that follows a stream of versions is as large as its facts and not as everything they ever held.
///
/// A new term takes the smallest free ID, so IDs stay dense. They are assigned deterministically
/// from the evaluations an index went through and never leave it. An update reads two versions
/// under one dictionary: the one it starts from, no fact of which holds a free ID, and the one it
/// makes. Terms are dropped only at its end, so an ID means the same in both.
#[derive(Clone)]
pub(crate) struct Dict {
    terms: PVec<Option<Term>>,
    /// `[hash >> 32, hash as u32, id]`.
    index: Tree<()>,
    /// The number of columns of stored facts that hold each term.
    uses: PVec<Option<NonZeroU64>, 8>,
    /// The IDs below this one are the constants', which stay.
    constants: Id,
    /// Each end of a maximal free interval points to the other (a singleton to itself).
    free: Tree<Id>,
    next: Id,
    /// The terms interned since the dictionary was settled.
    unsettled: Vec<Id>,
}

impl Dict {
    /// A dictionary of the constants `terms`, all different: constant `i` has ID `i`.
    pub(crate) fn new(terms: &[Term]) -> std::result::Result<Self, Full> {
        let mut d = Dict {
            terms: PVec::new(),
            index: Tree::new(3),
            uses: PVec::new(),
            constants: 0,
            free: Tree::new(1),
            next: 0,
            unsettled: Vec::new(),
        };
        for t in terms {
            d.intern(t.clone(), &mut 0)?;
        }
        d.constants = d.next;
        Ok(d)
    }

    /// The term of an interned ID.
    pub(crate) fn term(&self, id: Id) -> &Term {
        self.get(id).expect("interned term")
    }

    /// The term that has the ID, if any.
    pub(crate) fn get(&self, id: Id) -> Option<&Term> {
        self.terms.get(id as usize).and_then(Option::as_ref)
    }

    /// The ID of `t`, if interned.
    pub(crate) fn lookup(&self, t: &Term) -> Option<Id> {
        self.find(hash(t), |term| term == t)
    }

    /// The ID of the string `s`, if interned.
    pub(crate) fn lookup_str(&self, s: &str) -> Option<Id> {
        self.find(hash_str(s), |term| term.as_str() == Some(s))
    }

    /// The ID of the term with hash `h` that `is` accepts.
    fn find(&self, h: u64, is: impl Fn(&Term) -> bool) -> Option<Id> {
        let mut found = None;
        self.index.scan(&[(h >> 32) as u32, h as u32], &mut |k, _| {
            found = is(self.term(k[2])).then_some(k[2]);
            found.is_none()
        });
        found
    }

    /// The ID of `t`, interning it if needed. `copies` counts copied or new storage nodes.
    pub(crate) fn intern(&mut self, t: Term, copies: &mut u64) -> std::result::Result<Id, Full> {
        if let Some(id) = self.lookup(&t) {
            return Ok(id);
        }
        let mut free = None;
        self.free.scan(&[], &mut |k, &last| {
            free = Some((k[0], last));
            false
        });
        let id = match free {
            Some((id, last)) => {
                self.free.remove(&[id], copies);
                if id < last {
                    self.mark_free(id + 1, last, copies);
                }
                id
            }
            None if self.next == UNDEFINED => return Err(Full),
            None => {
                self.next += 1;
                self.next - 1
            }
        };
        let h = hash(&t);
        let mut cs = CopyStats::default();
        self.terms.set(id as usize, Some(t), &mut cs);
        *copies += cs.copied + cs.created;
        self.index
            .insert(&[(h >> 32) as u32, h as u32, id], (), copies);
        self.unsettled.push(id);
        Ok(id)
    }

    /// One more than the largest ID in use.
    pub(crate) fn bound(&self) -> usize {
        self.next as usize
    }

    /// Ends a full evaluation: `uses[id]` columns of its facts hold the term `id`. Drops the terms
    /// without a use.
    pub(crate) fn settle_all(&mut self, uses: &[u64]) {
        let slots: Vec<Option<NonZeroU64>> = uses.iter().map(|n| NonZeroU64::new(*n)).collect();
        self.uses = PVec::from_dense(&slots);
        self.unsettled = Vec::new();
        let unused = (self.constants..self.next).filter(|id| slots[*id as usize].is_none());
        self.drop_terms(unused.collect(), &mut 0);
    }

    /// Ends an update that changed the numbers of uses by `changes`. Drops the terms that lost
    /// their last use and those interned without getting one.
    pub(crate) fn settle(&mut self, mut changes: BTreeMap<Id, i64>, copies: &mut u64) {
        for id in std::mem::take(&mut self.unsettled) {
            changes.entry(id).or_default();
        }
        let mut unused = Vec::new();
        for (id, change) in changes {
            let mut used = self.uses.get(id as usize).is_some();
            if change != 0 {
                let mut cs = CopyStats::default();
                used = self.uses.update(id as usize, &mut cs, |slot| {
                    let uses = slot.map_or(0, NonZeroU64::get).checked_add_signed(change);
                    *slot = NonZeroU64::new(uses.expect("only facts that were stored are deleted"));
                    slot.is_some()
                });
                *copies += cs.copied + cs.created;
            }
            if !used && id >= self.constants {
                unused.push(id);
            }
        }
        self.drop_terms(unused, copies);
    }

    fn mark_free(&mut self, first: Id, last: Id, copies: &mut u64) {
        self.free.insert(&[first], last, copies);
        if first != last {
            self.free.insert(&[last], first, copies);
        }
    }

    /// Drops the terms `ids`, in ascending order, and frees their IDs.
    fn drop_terms(&mut self, ids: Vec<Id>, copies: &mut u64) {
        for id in ids.into_iter().rev() {
            cancel::poll();
            let mut cs = CopyStats::default();
            let term = self.terms.set(id as usize, None, &mut cs);
            *copies += cs.copied + cs.created;
            let h = hash(&term.expect("interned term"));
            self.index.remove(&[(h >> 32) as u32, h as u32, id], copies);
            let first = id
                .checked_sub(1)
                .and_then(|left| self.free.remove(&[left], copies))
                .unwrap_or(id);
            if id + 1 == self.next {
                if first < id {
                    self.free.remove(&[first], copies);
                }
                self.next = first;
            } else {
                let last = self.free.remove(&[id + 1], copies).unwrap_or(id);
                self.mark_free(first, last, copies);
            }
        }
    }

    /// The terms and their numbers of uses, checked against each other.
    #[cfg(test)]
    pub(crate) fn contents(&self) -> BTreeMap<Id, u64> {
        assert_eq!(self.terms.len(), self.index.len());
        assert!(self.unsettled.is_empty());
        let mut out = BTreeMap::new();
        self.terms.for_each(|id, term| {
            assert_eq!(self.lookup(term.as_ref().unwrap()), Some(id as Id));
            let uses = self.uses.get(id).map_or(0, |n| n.unwrap().get());
            assert!(
                uses > 0 || id < self.constants as usize,
                "{term:?} has no use"
            );
            out.insert(id as Id, uses);
        });
        assert_eq!(self.uses.len(), out.values().filter(|n| **n > 0).count());
        let mut unused = 0;
        self.free.scan(&[], &mut |k, &other| {
            assert!(k[0] + 1 < self.next && !out.contains_key(&k[0]));
            assert_eq!(self.free.get(&[other]), Some(&k[0]));
            if k[0] <= other {
                assert!(out.range(k[0]..=other).next().is_none());
                unused += (other - k[0] + 1) as usize;
            }
            true
        });
        assert_eq!(out.len() + unused, self.bound());
        out
    }

    /// Assigns IDs from `next` on, as if terms had all the others.
    #[cfg(test)]
    pub(crate) fn skip_to(&mut self, next: Id) {
        self.next = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_decide_how_trees_look_and_never_change() {
        assert_eq!(hash_str("ada"), 0x93e5_afbb_f7b5_9d31);
        let mut h = Hasher::new();
        h.value(&vec![Value::Int(-1), Value::from("ada"), Value::Float(0.5)].into());
        assert_eq!(h.finish(), 0x78d9_5fac_1134_3ce2);
    }

    #[test]
    fn unused_label_ids_form_one_range_below_the_last_label() {
        let mut d = Dict::new(&[]).unwrap();
        for i in 0..1040 {
            d.intern(Term::Str(i.to_string().into()), &mut 0).unwrap();
        }
        d.settle_all(&[1; 1040]);
        let sibling = d.clone();
        for ids in [0..500, 501..1039, 500..501] {
            d.settle(ids.map(|i| (i, -1)).collect(), &mut 0);
        }
        assert_eq!(d.free.len(), 2);
        d.settle(BTreeMap::from([(1039, -1)]), &mut 0);
        assert_eq!((d.bound(), d.free.len()), (0, 0));
        assert_eq!(sibling.lookup_str("500"), Some(500));
    }

    #[test]
    fn the_total_order_is_consistent_with_exact_equality() {
        let nan = f64::NAN;
        let terms = [
            Term::Bool(false),
            Term::Bool(true),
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
            Term::Float(-nan),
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
        let mut d = Dict::new(&[Term::from("a"), Term::Int(1)]).unwrap();
        let mut copies = 0;
        let snapshot = d.clone();
        let x = d.intern(Term::Float(1.0), &mut copies).unwrap();
        assert_eq!(x, 2);
        assert_eq!(d.intern(Term::from("a"), &mut copies).unwrap(), 0);
        assert_eq!(snapshot.lookup(&Term::Float(1.0)), None);
        assert_eq!(d.lookup(&Term::Float(1.0)), Some(2));
        assert_eq!(d.term(1), &Term::Int(1));
    }
}
