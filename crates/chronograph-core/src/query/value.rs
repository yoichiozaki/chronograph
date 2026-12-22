//! Values during evaluation, their comparisons and arithmetic.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use super::syntax::BinOp;
use crate::attrs::{Attrs, Value};
use crate::error::{Error, Result};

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
    List(Vec<V>),
    Map(BTreeMap<Arc<str>, V>),
    Node(u32),
    Edge(u32, u32),
}

/// The slots of variables by name. Names are short and few, so they are hashed with FNV-1a
/// (deterministic, and several times cheaper than the default SipHash on a one-letter name).
pub(crate) type Slots = std::collections::HashMap<String, usize, BuildHasherDefault<NameHasher>>;

#[derive(Default)]
pub(crate) struct NameHasher(u64);

impl Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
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
            Value::List(items) => V::List(items.iter().map(V::from_value).collect()),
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
        }
    }

    pub(crate) fn number(&self) -> Option<f64> {
        match self {
            V::Int(i) => Some(*i as f64),
            V::Float(x) => Some(*x),
            _ => None,
        }
    }

    /// The value as an attribute value: `None` for a node, a relationship or a list or map
    /// holding one (they cannot be stored).
    pub(crate) fn to_attr(&self) -> Option<Value> {
        Some(match self {
            V::Null => Value::Null,
            V::Bool(b) => Value::Bool(*b),
            V::Int(i) => Value::Int(*i),
            V::Float(x) => Value::Float(*x),
            V::Str(s) => Value::Str(s.clone()),
            V::List(items) => Value::from(
                items
                    .iter()
                    .map(V::to_attr)
                    .collect::<Option<Vec<Value>>>()?,
            ),
            V::Map(map) => Value::Map(Arc::new(
                map.iter()
                    .map(|(k, v)| Some((k.clone(), v.to_attr()?)))
                    .collect::<Option<Attrs>>()?,
            )),
            V::Node(_) | V::Edge(..) => return None,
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

/// The total order of `ORDER BY`, `min`, `max`, grouping and `DISTINCT`: maps, nodes,
/// relationships, lists, strings, booleans, numbers, then null; numbers by value (`1 = 1.0`),
/// nodes by `nodes` (the ID order of the view), relationships by their ends.
pub(crate) fn cmp_with(a: &V, b: &V, nodes: &impl Fn(u32, u32) -> Ordering) -> Ordering {
    fn rank(v: &V) -> u8 {
        match v {
            V::Map(_) => 0,
            V::Node(_) => 1,
            V::Edge(..) => 2,
            V::List(_) => 3,
            V::Str(_) => 4,
            V::Bool(_) => 5,
            V::Int(_) | V::Float(_) => 6,
            V::Null => 7,
        }
    }
    match (a, b) {
        (V::Map(x), V::Map(y)) => {
            for ((kx, vx), (ky, vy)) in x.iter().zip(y.iter()) {
                let o = kx
                    .as_bytes()
                    .cmp(ky.as_bytes())
                    .then_with(|| cmp_with(vx, vy, nodes));
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        (V::Node(x), V::Node(y)) => nodes(*x, *y),
        (V::Edge(a1, b1), V::Edge(a2, b2)) => nodes(*a1, *a2).then_with(|| nodes(*b1, *b2)),
        (V::List(x), V::List(y)) => {
            for (p, q) in x.iter().zip(y) {
                let o = cmp_with(p, q, nodes);
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        (V::Str(x), V::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (V::Bool(x), V::Bool(y)) => x.cmp(y),
        (V::Int(_) | V::Float(_), V::Int(_) | V::Float(_)) => cmp_numbers(a, b),
        _ => rank(a).cmp(&rank(b)),
    }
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
        (V::List(x), V::List(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            let mut unknown = false;
            for (p, q) in x.iter().zip(y) {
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
pub(crate) enum Order {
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
pub(crate) fn compare(a: &V, b: &V) -> Option<Order> {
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
            for (p, q) in x.iter().zip(y) {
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
    let mut out = Vec::new();
    if let Some(m) = attrs {
        if let Some(Value::Str(s)) = m.get("label") {
            out.push(s.clone());
        }
        if let Some(Value::List(items)) = m.get("labels") {
            for item in items.iter() {
                if let Value::Str(s) = item
                    && !out.contains(s)
                {
                    out.push(s.clone());
                }
            }
        }
    }
    out
}

pub(crate) fn attrs_map(attrs: Option<&Attrs>) -> V {
    V::Map(
        attrs
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), V::from_value(v)))
                    .collect()
            })
            .unwrap_or_default(),
    )
}

pub(crate) fn arithmetic(op: BinOp, a: V, b: V) -> Result<V> {
    let overflow = || err("integer overflow");
    Ok(match (op, a, b) {
        (_, V::Null, _) | (_, _, V::Null) => V::Null,
        (BinOp::Add, V::List(mut x), V::List(y)) => {
            x.extend(y);
            V::List(x)
        }
        (BinOp::Add, V::List(mut x), y) => {
            x.push(y);
            V::List(x)
        }
        (BinOp::Add, x, V::List(mut y)) => {
            y.insert(0, x);
            V::List(y)
        }
        (BinOp::Add, V::Str(x), V::Str(y)) => V::Str(format!("{x}{y}").into()),
        (BinOp::Add, V::Str(x), y @ (V::Int(_) | V::Float(_) | V::Bool(_))) => {
            V::Str(format!("{x}{}", scalar_text(&y)).into())
        }
        (BinOp::Add, x @ (V::Int(_) | V::Float(_) | V::Bool(_)), V::Str(y)) => {
            V::Str(format!("{}{y}", scalar_text(&x)).into())
        }
        (op, V::Int(x), V::Int(y)) => V::Int(match op {
            BinOp::Add => x.checked_add(y).ok_or_else(overflow)?,
            BinOp::Sub => x.checked_sub(y).ok_or_else(overflow)?,
            BinOp::Mul => x.checked_mul(y).ok_or_else(overflow)?,
            BinOp::Div if y == 0 => return Err(err("division by zero")),
            BinOp::Div => x.checked_div(y).ok_or_else(overflow)?,
            BinOp::Mod if y == 0 => return Err(err("division by zero")),
            _ => x.checked_rem(y).ok_or_else(overflow)?,
        }),
        (op, x, y) => match (x.number(), y.number()) {
            (Some(p), Some(q)) => V::Float(match op {
                BinOp::Add => p + q,
                BinOp::Sub => p - q,
                BinOp::Mul => p * q,
                BinOp::Div => p / q,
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
