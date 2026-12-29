//! Attribute values ("property bags") stored on nodes and edges.
//!
//! Every node and every edge can carry a map from string keys to JSON-like [`Value`]s. Attributes
//! are versioned like the rest of the graph: commits record per-key changes, [`crate::diff`]
//! reports them, [`crate::Graph::apply_diff`] and [`crate::merge()`] combine them key by key, and
//! the snapshot format and the content digest include them. They live in persistent maps next to
//! the adjacency, so an edit copies only the touched entries; everything else stays shared
//! between versions.
//!
//! Attributes are separate from the edge *weight*: weights stay exact nonnegative integers (the
//! incremental indexes rely on that), while an attribute can hold any number, including negative
//! and floating-point values that the algorithm library can use as weights.
//!
//! ```
//! use chronograph_core::{Graph, Value};
//!
//! let mut g = Graph::directed();
//! g.add_nodes(["a", "b"])?;
//! g.add_edge("a", "b", 1)?;
//! g.set_node_attr("a", "kind", "depot")?;
//! g.set_edge_attr("a", "b", "cost", 2.5)?;
//! let v1 = g.commit("v1");
//! assert_eq!(v1.node_attr("a", "kind")?, Some(Value::from("depot")));
//! assert_eq!(v1.edge_attrs("a", "b")?.get("cost"), Some(&Value::Float(2.5)));
//! # Ok::<(), chronograph_core::Error>(())
//! ```

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

/// Maximum nesting depth of lists and maps in one [`Value`] (a scalar has depth 0, `[1]` has
/// depth 1). Deeper values are rejected by every mutation and by the decoder.
pub const MAX_VALUE_DEPTH: usize = 32;

/// A JSON-like attribute value.
///
/// Equality is structural and exact: integers and floats are different types (`Int(1) !=
/// Float(1.0)`), and floats compare by their bit pattern, so a NaN equals the same NaN and
/// `0.0 != -0.0`. An attribute therefore changes exactly when its stored representation
/// changes, which keeps diffs, merges and digests well defined.
#[derive(Clone)]
pub enum Value {
    /// No value (JSON `null`, Python `None`); allowed only inside lists and maps, since an
    /// attribute itself is either set to a value or not set.
    Null,
    /// A boolean.
    Bool(bool),
    /// A signed 64-bit integer.
    Int(i64),
    /// An IEEE 754 double (NaN and infinities included).
    Float(f64),
    /// A UTF-8 string.
    Str(Arc<str>),
    /// An ordered list of values.
    List(Arc<[Value]>),
    /// A map from string keys to values, keys in UTF-8 byte order.
    Map(Arc<Attrs>),
}

/// The attributes of one node or edge, and the entries of a [`Value::Map`]: string keys in UTF-8
/// byte order.
pub type Attrs = BTreeMap<Arc<str>, Value>;

/// The string `label`, then the strings of `labels`, in order of first occurrence.
pub(crate) fn node_labels(label: Option<&Value>, labels: Option<&Value>) -> Vec<Arc<str>> {
    let mut out = Vec::new();
    if let Some(Value::Str(s)) = label {
        out.push(s.clone());
    }
    if let Some(Value::List(items)) = labels {
        let mut seen = HashSet::new();
        if let Some(Value::Str(s)) = label {
            seen.insert(s.as_ref());
        }
        for item in items.iter() {
            crate::cancel::poll();
            if let Value::Str(s) = item
                && seen.insert(s.as_ref())
            {
                out.push(s.clone());
            }
        }
    }
    out
}

/// A shared empty attribute map (what nodes and edges without attributes report).
pub(crate) fn empty_attrs() -> Arc<Attrs> {
    static EMPTY: OnceLock<Arc<Attrs>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Attrs::new())).clone()
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::List(a), Value::List(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Value {}

/// Dismantles uniquely owned nested lists and maps iteratively, so that dropping a value of any
/// depth uses a bounded amount of stack (the default drop would recurse once per level).
impl Drop for Value {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        detach_containers(self, &mut stack);
        while let Some(mut value) = stack.pop() {
            detach_containers(&mut value, &mut stack);
        }
    }
}

/// Moves the lists and maps nested directly in `value` onto `stack` (leaving nulls behind) when
/// `value` is their only owner, so that dropping `value` afterwards does not descend into them.
fn detach_containers(value: &mut Value, stack: &mut Vec<Value>) {
    match value {
        Value::List(items) => {
            if let Some(items) = Arc::get_mut(items) {
                for item in items.iter_mut().filter(|v| v.is_container()) {
                    stack.push(std::mem::replace(item, Value::Null));
                }
            }
        }
        Value::Map(map) => {
            if let Some(map) = Arc::get_mut(map) {
                for item in map.values_mut().filter(|v| v.is_container()) {
                    stack.push(std::mem::replace(item, Value::Null));
                }
            }
        }
        _ => {}
    }
}

/// Pushes the lists and maps nested directly in `value` onto `stack` with nesting level `level`.
fn push_containers<'a>(value: &'a Value, level: usize, stack: &mut Vec<(&'a Value, usize)>) {
    let containers = |v: &&'a Value| v.is_container();
    match value {
        Value::List(items) => stack.extend(items.iter().filter(containers).map(|v| (v, level))),
        Value::Map(map) => stack.extend(map.values().filter(containers).map(|v| (v, level))),
        _ => {}
    }
}

impl Value {
    /// Nesting depth: 0 for scalars, one more than the deepest element for lists and maps.
    /// Computed without recursion, so values of any depth can be measured.
    pub fn depth(&self) -> usize {
        let mut deepest = 0;
        let mut stack = Vec::new();
        if self.is_container() {
            stack.push((self, 1));
        }
        while let Some((value, level)) = stack.pop() {
            deepest = deepest.max(level);
            push_containers(value, level + 1, &mut stack);
        }
        deepest
    }

    fn is_container(&self) -> bool {
        matches!(self, Value::List(_) | Value::Map(_))
    }

    /// The type name used in messages: `null`, `bool`, `int`, `float`, `str`, `list` or `map`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "str",
            Value::List(_) => "list",
            Value::Map(_) => "map",
        }
    }

    /// The boolean, if this is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The integer, if this is one.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// The number as a float: a float itself, or an integer converted to the nearest double.
    /// `None` for every other type (booleans are not numbers).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(x) => Some(*x),
            _ => None,
        }
    }

    /// The string, if this is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The elements, if this is a list.
    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(items) => Some(items),
            _ => None,
        }
    }

    /// The entries, if this is a map.
    pub fn as_map(&self) -> Option<&Attrs> {
        match self {
            Value::Map(map) => Some(map),
            _ => None,
        }
    }

    /// Whether this is [`Value::Null`].
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
}

/// JSON-like text: `null`, `true`, `3`, `2.5`, `"text"`, `[1, 2]`, `{"k": 1}`; floats keep a
/// decimal point or exponent (`1.0`), and NaN and infinities print as `NaN`, `inf`, `-inf`.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x:?}"),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::List(items) => {
                write!(f, "[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, "]")
            }
            Value::Map(map) => {
                write!(f, "{{")?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k:?}: {v}")?;
                }
                write!(f, "}}")
            }
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<i64> for Value {
    fn from(i: i64) -> Self {
        Value::Int(i)
    }
}

impl From<i32> for Value {
    fn from(i: i32) -> Self {
        Value::Int(i64::from(i))
    }
}

impl From<u32> for Value {
    fn from(i: u32) -> Self {
        Value::Int(i64::from(i))
    }
}

impl From<f64> for Value {
    fn from(x: f64) -> Self {
        Value::Float(x)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.into())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Str(s.into())
    }
}

impl From<Arc<str>> for Value {
    fn from(s: Arc<str>) -> Self {
        Value::Str(s)
    }
}

impl From<Vec<Value>> for Value {
    fn from(items: Vec<Value>) -> Self {
        Value::List(items.into())
    }
}

impl From<Attrs> for Value {
    fn from(map: Attrs) -> Self {
        Value::Map(Arc::new(map))
    }
}

/// Validates a value for storage as an attribute: not null at the top level (an attribute is
/// either set to a value or not set; nulls may appear inside lists and maps) and nested at most
/// [`MAX_VALUE_DEPTH`] levels deep.
pub(crate) fn check_value(value: &Value) -> crate::Result<()> {
    check_attribute(value, MAX_VALUE_DEPTH, "attribute values")
}

pub(crate) fn check_attribute(value: &Value, limit: usize, what: &str) -> crate::Result<()> {
    if value.is_null() {
        return Err(crate::Error::InvalidArgument(
            "an attribute cannot be set to null; remove it instead".into(),
        ));
    }
    if !fits_depth(value, limit) {
        return Err(crate::Error::InvalidArgument(format!(
            "{what} may nest at most {limit} levels deep"
        )));
    }
    Ok(())
}

/// Whether `value` nests at most `levels` levels deep. It never descends below that bound, so
/// the check recurses at most `levels + 1` calls deep however deep the value is.
fn fits_depth(value: &Value, levels: usize) -> bool {
    match value {
        Value::List(items) => levels > 0 && items.iter().all(|v| fits_depth(v, levels - 1)),
        Value::Map(map) => levels > 0 && map.values().all(|v| fits_depth(v, levels - 1)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equality_is_exact_and_typed() {
        assert_eq!(Value::Float(f64::NAN), Value::Float(f64::NAN));
        assert_ne!(Value::Float(0.0), Value::Float(-0.0));
        assert_ne!(Value::Int(1), Value::Float(1.0));
        assert_ne!(Value::Bool(true), Value::Int(1));
        let list = Value::from(vec![Value::Int(1), Value::from("x")]);
        assert_eq!(list.clone(), list);
        assert_eq!(list.depth(), 1);
        let mut map = Attrs::new();
        map.insert("inner".into(), list.clone());
        let nested = Value::from(map);
        assert_eq!(nested.depth(), 2);
        assert_eq!(
            nested.to_string(),
            r#"{"inner": [1, "x"]}"#,
            "display is JSON-like"
        );
        assert_eq!(Value::Float(1.0).to_string(), "1.0");
        assert_eq!(Value::Float(f64::NEG_INFINITY).to_string(), "-inf");
    }

    #[test]
    fn depth_limit() {
        let mut v = Value::Int(0);
        for _ in 0..MAX_VALUE_DEPTH {
            v = Value::from(vec![v]);
        }
        assert!(check_value(&v).is_ok());
        let deeper = Value::from(vec![v]);
        assert!(matches!(
            check_value(&deeper),
            Err(crate::Error::InvalidArgument(_))
        ));
        // Null only inside containers.
        assert!(check_value(&Value::Null).is_err());
        assert!(check_value(&Value::from(vec![Value::Null])).is_ok());
        // The deepest branch counts, wherever it is: [1, {"a": [[2]], "b": 3}, []] has depth 4.
        let mut map = Attrs::new();
        map.insert(
            "a".into(),
            Value::from(vec![Value::from(vec![Value::Int(2)])]),
        );
        map.insert("b".into(), Value::Int(3));
        let mixed = Value::from(vec![Value::Int(1), Value::from(map), Value::from(vec![])]);
        assert_eq!(mixed.depth(), 4);
        assert_eq!(Value::from(vec![]).depth(), 1);
        assert_eq!(Value::from(Attrs::new()).depth(), 1);
        assert!(fits_depth(&mixed, 4) && !fits_depth(&mixed, 3));
    }

    #[test]
    fn numeric_views() {
        assert_eq!(Value::Int(-3).as_f64(), Some(-3.0));
        assert_eq!(Value::Float(2.5).as_f64(), Some(2.5));
        assert_eq!(Value::Bool(true).as_f64(), None);
        assert_eq!(Value::from("s").as_str(), Some("s"));
        assert_eq!(Value::Null.type_name(), "null");
    }
}
