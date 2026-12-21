//! Evaluation of parsed queries on one snapshot (see the [module docs](super)).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::QueryResult;
use super::syntax::{BinOp, Dir, Expr, NodePat, Query, RelPat, Return};
use crate::algorithms::frozen::Frozen;
use crate::attrs::{Attrs, Value};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A value during evaluation: attribute values plus nodes and edges (node indexes of the frozen
/// view; an edge as `(tail, head)`, undirected edges with the smaller index first).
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

fn err(message: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(format!("query: {message}"))
}

impl V {
    fn from_value(value: &Value) -> V {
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

    fn type_name(&self) -> &'static str {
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

    fn number(&self) -> Option<f64> {
        match self {
            V::Int(i) => Some(*i as f64),
            V::Float(x) => Some(*x),
            _ => None,
        }
    }
}

/// `2^63` as a float: the floats whose integer part is an `i64` are exactly those in
/// `[-2^63, 2^63)`.
const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;

/// The integer part of `f` if it is an `i64`; `None` for NaN, infinities and values outside
/// `[-2^63, 2^63)`.
fn float_to_int(f: f64) -> Option<i64> {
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

/// The total order of `ORDER BY`, grouping and `DISTINCT`: maps, nodes, relationships, lists,
/// strings, booleans, numbers, then null; numbers by value (`1 = 1.0`).
pub(crate) fn cmp_total(a: &V, b: &V) -> Ordering {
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
            let xs: Vec<_> = x.iter().collect();
            let ys: Vec<_> = y.iter().collect();
            for ((kx, vx), (ky, vy)) in xs.iter().zip(&ys) {
                let o = kx
                    .as_bytes()
                    .cmp(ky.as_bytes())
                    .then_with(|| cmp_total(vx, vy));
                if o != Ordering::Equal {
                    return o;
                }
            }
            xs.len().cmp(&ys.len())
        }
        (V::Node(x), V::Node(y)) => x.cmp(y),
        (V::Edge(a1, b1), V::Edge(a2, b2)) => (a1, b1).cmp(&(a2, b2)),
        (V::List(x), V::List(y)) => {
            for (p, q) in x.iter().zip(y) {
                let o = cmp_total(p, q);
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

/// A row or a key ordered by [`cmp_total`], for grouping and `DISTINCT`.
struct Key(Vec<V>);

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
fn equal(a: &V, b: &V) -> Option<bool> {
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

fn truth(v: &V, what: &str) -> Result<Option<bool>> {
    match v {
        V::Bool(b) => Ok(Some(*b)),
        V::Null => Ok(None),
        other => Err(err(format!(
            "{what} needs a boolean, got a {}",
            other.type_name()
        ))),
    }
}

fn bool_or_null(b: Option<bool>) -> V {
    b.map_or(V::Null, V::Bool)
}

type Row = Vec<Option<V>>;

/// Evaluation context of one query.
struct Cx<'a> {
    snapshot: &'a Snapshot,
    g: &'a Frozen,
    params: &'a BTreeMap<String, Value>,
    slots: HashMap<String, usize>,
}

/// Names visible while evaluating: pattern variables and, after `RETURN`, column aliases.
struct Scope<'r> {
    row: &'r Row,
    aliases: Option<&'r HashMap<String, V>>,
}

const AGGREGATES: [&str; 6] = ["count", "sum", "avg", "min", "max", "collect"];

/// Scalar functions (names in lowercase).
const FUNCTIONS: [&str; 35] = [
    "coalesce",
    "range",
    "id",
    "weight",
    "startnode",
    "endnode",
    "type",
    "labels",
    "properties",
    "keys",
    "degree",
    "out_degree",
    "outdegree",
    "in_degree",
    "indegree",
    "size",
    "length",
    "head",
    "last",
    "tail",
    "reverse",
    "abs",
    "sign",
    "ceil",
    "floor",
    "round",
    "sqrt",
    "exp",
    "log",
    "tointeger",
    "tofloat",
    "tostring",
    "tolower",
    "toupper",
    "trim",
];

/// `Error` for a call of an unknown function anywhere in `e`, or a call with the wrong number of
/// arguments or a `*` or `DISTINCT` the function does not take: checked before any row is
/// evaluated.
fn check_functions(e: &Expr) -> Result<()> {
    match e {
        Expr::Call {
            name,
            distinct,
            star,
            args,
        } => {
            let aggregate = is_aggregate(name);
            if !FUNCTIONS.contains(&name.as_str()) && !aggregate {
                return Err(err(format!("unknown function {name}()")));
            }
            if *star && (name != "count" || !args.is_empty()) {
                return Err(err("only count(*) takes *"));
            }
            if *distinct && !aggregate {
                return Err(err(format!("{name}() does not take DISTINCT")));
            }
            let expected = match name.as_str() {
                _ if *star => None,
                "coalesce" if args.is_empty() => Some("at least 1 argument"),
                "coalesce" => None,
                "range" if !(2..=3).contains(&args.len()) => Some("2 or 3 arguments"),
                "range" => None,
                _ if args.len() != 1 => Some("1 argument"),
                _ => None,
            };
            if let Some(expected) = expected {
                return Err(err(format!(
                    "{name}() takes {expected}, got {}",
                    args.len()
                )));
            }
            args.iter().try_for_each(check_functions)
        }
        Expr::Prop(x, _) | Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) => check_functions(x),
        Expr::Index(a, b) | Expr::Binary(_, a, b) => {
            check_functions(a)?;
            check_functions(b)
        }
        Expr::List(items) => items.iter().try_for_each(check_functions),
        Expr::Map(items) => items.iter().try_for_each(|(_, x)| check_functions(x)),
        Expr::Lit(_) | Expr::Null | Expr::Param(_) | Expr::Var(_) => Ok(()),
    }
}

fn is_aggregate(name: &str) -> bool {
    AGGREGATES.contains(&name)
}

fn has_aggregate(e: &Expr) -> bool {
    match e {
        Expr::Call { name, args, .. } => is_aggregate(name) || args.iter().any(has_aggregate),
        Expr::Prop(x, _) | Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) => has_aggregate(x),
        Expr::Index(a, b) | Expr::Binary(_, a, b) => has_aggregate(a) || has_aggregate(b),
        Expr::List(items) => items.iter().any(has_aggregate),
        Expr::Map(items) => items.iter().any(|(_, x)| has_aggregate(x)),
        Expr::Lit(_) | Expr::Null | Expr::Param(_) | Expr::Var(_) => false,
    }
}

/// Every variable an expression mentions.
fn variables<'e>(e: &'e Expr, out: &mut Vec<&'e str>) {
    match e {
        Expr::Var(v) => out.push(v),
        Expr::Call { args, .. } => args.iter().for_each(|a| variables(a, out)),
        Expr::Prop(x, _) | Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) => variables(x, out),
        Expr::Index(a, b) | Expr::Binary(_, a, b) => {
            variables(a, out);
            variables(b, out);
        }
        Expr::List(items) => items.iter().for_each(|x| variables(x, out)),
        Expr::Map(items) => items.iter().for_each(|(_, x)| variables(x, out)),
        Expr::Lit(_) | Expr::Null | Expr::Param(_) => {}
    }
}

/// The first parameter `e` mentions that `params` lacks.
fn missing_param<'e>(e: &'e Expr, params: &BTreeMap<String, Value>) -> Option<&'e str> {
    let sub = |x: &'e Expr| missing_param(x, params);
    match e {
        Expr::Param(name) => (!params.contains_key(name)).then_some(name.as_str()),
        Expr::Call { args, .. } => args.iter().find_map(sub),
        Expr::Prop(x, _) | Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) => sub(x),
        Expr::Index(a, b) | Expr::Binary(_, a, b) => sub(a).or_else(|| sub(b)),
        Expr::List(items) => items.iter().find_map(sub),
        Expr::Map(items) => items.iter().find_map(|(_, x)| sub(x)),
        Expr::Lit(_) | Expr::Null | Expr::Var(_) => None,
    }
}

/// Every expression of a query: pattern properties, `WHERE`, `RETURN` items, `ORDER BY`,
/// `SKIP` and `LIMIT`.
fn expressions(q: &Query) -> Vec<&Expr> {
    let mut out = Vec::new();
    for clause in &q.matches {
        for p in &clause.patterns {
            out.extend(p.start.props.iter().map(|(_, e)| e));
            for (rel, node) in &p.steps {
                out.extend(rel.props.iter().map(|(_, e)| e));
                out.extend(node.props.iter().map(|(_, e)| e));
            }
        }
        out.extend(&clause.filter);
    }
    let ret = &q.ret;
    out.extend(ret.items.iter().map(|(e, _)| e));
    out.extend(ret.order.iter().map(|(e, _)| e));
    out.extend(ret.skip.iter().chain(&ret.limit));
    out
}

/// The first variable that `e` reads outside aggregate calls, outside the subexpressions equal
/// to one of `keys`, and for which `allowed` is false: a value that one result row cannot
/// determine after aggregation or `DISTINCT`.
fn ungrouped<'e>(e: &'e Expr, keys: &[&Expr], allowed: &dyn Fn(&str) -> bool) -> Option<&'e str> {
    if keys.contains(&e) {
        return None;
    }
    let sub = |x: &'e Expr| ungrouped(x, keys, allowed);
    match e {
        Expr::Var(v) => (!allowed(v)).then_some(v.as_str()),
        Expr::Call { name, args, .. } => {
            if is_aggregate(name) {
                None
            } else {
                args.iter().find_map(sub)
            }
        }
        Expr::Prop(x, _) | Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) => sub(x),
        Expr::Index(a, b) | Expr::Binary(_, a, b) => sub(a).or_else(|| sub(b)),
        Expr::List(items) => items.iter().find_map(sub),
        Expr::Map(items) => items.iter().find_map(|(_, x)| sub(x)),
        Expr::Lit(_) | Expr::Null | Expr::Param(_) => None,
    }
}

/// `e` with every subexpression (outside aggregate calls) that equals the expression of a
/// `RETURN` item replaced by a reference to that item's column, so that `ORDER BY` after
/// aggregation or `DISTINCT` reads the returned value.
fn to_columns(e: &Expr, items: &[(Expr, String)]) -> Expr {
    if let Some((_, column)) = items.iter().find(|(x, _)| x == e) {
        return Expr::Var(column.clone());
    }
    let sub = |x: &Expr| Box::new(to_columns(x, items));
    match e {
        Expr::Call {
            name,
            distinct,
            star,
            args,
        } if !is_aggregate(name) => Expr::Call {
            name: name.clone(),
            distinct: *distinct,
            star: *star,
            args: args.iter().map(|a| to_columns(a, items)).collect(),
        },
        Expr::Prop(x, key) => Expr::Prop(sub(x), key.clone()),
        Expr::Index(a, b) => Expr::Index(sub(a), sub(b)),
        Expr::List(xs) => Expr::List(xs.iter().map(|x| to_columns(x, items)).collect()),
        Expr::Map(xs) => Expr::Map(
            xs.iter()
                .map(|(k, x)| (k.clone(), to_columns(x, items)))
                .collect(),
        ),
        Expr::Neg(x) => Expr::Neg(sub(x)),
        Expr::Not(x) => Expr::Not(sub(x)),
        Expr::Binary(op, a, b) => Expr::Binary(*op, sub(a), sub(b)),
        Expr::IsNull(x, negated) => Expr::IsNull(sub(x), *negated),
        Expr::Call { .. } | Expr::Lit(_) | Expr::Null | Expr::Param(_) | Expr::Var(_) => e.clone(),
    }
}

impl<'a> Cx<'a> {
    fn node_attrs(&self, v: u32) -> Option<&'a Arc<Attrs>> {
        let state = self.snapshot.state();
        state.node_attr_map(self.g.handles[v as usize])
    }

    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&'a Arc<Attrs>> {
        let state = self.snapshot.state();
        let (a, b) = (self.g.handles[tail as usize], self.g.handles[head as usize]);
        let key = if self.g.directed || a <= b {
            (a, b)
        } else {
            (b, a)
        };
        state.edge_attr_map(key)
    }

    fn edge_weight(&self, tail: u32, head: u32) -> u64 {
        self.g
            .weight(tail as usize, head as usize)
            .expect("a bound edge exists")
    }

    fn to_value(&self, v: &V) -> Value {
        match v {
            V::Null => Value::Null,
            V::Bool(b) => Value::Bool(*b),
            V::Int(i) => Value::Int(*i),
            V::Float(x) => Value::Float(*x),
            V::Str(s) => Value::Str(s.clone()),
            V::List(items) => {
                Value::from(items.iter().map(|x| self.to_value(x)).collect::<Vec<_>>())
            }
            V::Map(map) => Value::Map(Arc::new(
                map.iter()
                    .map(|(k, x)| (k.clone(), self.to_value(x)))
                    .collect(),
            )),
            V::Node(n) => Value::Str(self.g.ids[*n as usize].clone()),
            V::Edge(u, w) => Value::from(vec![
                Value::Str(self.g.ids[*u as usize].clone()),
                Value::Str(self.g.ids[*w as usize].clone()),
            ]),
        }
    }

    fn eval(&self, e: &Expr, scope: &Scope<'_>, group: Option<&[&Row]>) -> Result<V> {
        let ev = |x: &Expr| self.eval(x, scope, group);
        Ok(match e {
            Expr::Lit(value) => V::from_value(value),
            Expr::Null => V::Null,
            Expr::Param(name) => match self.params.get(name) {
                Some(value) => V::from_value(value),
                None => return Err(err(format!("missing parameter ${name}"))),
            },
            Expr::Var(name) => {
                if let Some(v) = scope.aliases.and_then(|a| a.get(name)) {
                    return Ok(v.clone());
                }
                let slot = *self
                    .slots
                    .get(name)
                    .ok_or_else(|| err(format!("unknown variable `{name}`")))?;
                match scope.row.get(slot).and_then(Option::as_ref) {
                    Some(v) => v.clone(),
                    None => {
                        return Err(err(format!("variable `{name}` is used before it is bound")));
                    }
                }
            }
            Expr::Prop(x, key) => match ev(x)? {
                V::Null => V::Null,
                V::Node(n) => self
                    .node_attrs(n)
                    .and_then(|m| m.get(key.as_str()))
                    .map_or(V::Null, V::from_value),
                V::Edge(u, w) => self
                    .edge_attrs(u, w)
                    .and_then(|m| m.get(key.as_str()))
                    .map_or(V::Null, V::from_value),
                V::Map(map) => map.get(key.as_str()).cloned().unwrap_or(V::Null),
                other => {
                    return Err(err(format!(
                        "cannot read property `{key}` of a {}",
                        other.type_name()
                    )));
                }
            },
            Expr::Index(x, i) => match (ev(x)?, ev(i)?) {
                (V::Null, _) | (_, V::Null) => V::Null,
                (V::List(items), V::Int(k)) => {
                    let len = items.len() as i64;
                    let k = if k < 0 { len + k } else { k };
                    if (0..len).contains(&k) {
                        items[k as usize].clone()
                    } else {
                        V::Null
                    }
                }
                (V::Map(map), V::Str(k)) => map.get(&k).cloned().unwrap_or(V::Null),
                (V::Node(n), V::Str(k)) => self
                    .node_attrs(n)
                    .and_then(|m| m.get(&*k))
                    .map_or(V::Null, V::from_value),
                (V::Edge(u, w), V::Str(k)) => self
                    .edge_attrs(u, w)
                    .and_then(|m| m.get(&*k))
                    .map_or(V::Null, V::from_value),
                (a, b) => {
                    return Err(err(format!(
                        "cannot index a {} with a {}",
                        a.type_name(),
                        b.type_name()
                    )));
                }
            },
            Expr::List(items) => V::List(items.iter().map(ev).collect::<Result<_>>()?),
            Expr::Map(items) => V::Map(
                items
                    .iter()
                    .map(|(k, x)| Ok((Arc::from(k.as_str()), ev(x)?)))
                    .collect::<Result<_>>()?,
            ),
            Expr::Neg(x) => match ev(x)? {
                V::Null => V::Null,
                V::Int(i) => V::Int(i.checked_neg().ok_or_else(|| err("integer overflow"))?),
                V::Float(f) => V::Float(-f),
                other => return Err(err(format!("cannot negate a {}", other.type_name()))),
            },
            Expr::Not(x) => bool_or_null(truth(&ev(x)?, "NOT")?.map(|b| !b)),
            Expr::IsNull(x, negated) => V::Bool(matches!(ev(x)?, V::Null) != *negated),
            Expr::Binary(op, a, b) => self.binary(*op, a, b, scope, group)?,
            Expr::Call {
                name,
                distinct,
                star,
                args,
            } => {
                if is_aggregate(name) {
                    let Some(rows) = group else {
                        return Err(err(format!(
                            "{name}() is an aggregate and is only allowed in RETURN and ORDER BY"
                        )));
                    };
                    return self.aggregate(name, *distinct, *star, args, rows, scope);
                }
                if *star || *distinct {
                    return Err(err(format!("{name}() does not take * or DISTINCT")));
                }
                let values = args.iter().map(ev).collect::<Result<Vec<_>>>()?;
                self.function(name, values)?
            }
        })
    }

    fn binary(
        &self,
        op: BinOp,
        a: &Expr,
        b: &Expr,
        scope: &Scope<'_>,
        group: Option<&[&Row]>,
    ) -> Result<V> {
        let ev = |x: &Expr| self.eval(x, scope, group);
        match op {
            BinOp::And | BinOp::Or | BinOp::Xor => {
                let name = match op {
                    BinOp::And => "AND",
                    BinOp::Or => "OR",
                    _ => "XOR",
                };
                let x = truth(&ev(a)?, name)?;
                // Short-circuit like Kleene logic allows.
                match (op, x) {
                    (BinOp::And, Some(false)) => return Ok(V::Bool(false)),
                    (BinOp::Or, Some(true)) => return Ok(V::Bool(true)),
                    _ => {}
                }
                let y = truth(&ev(b)?, name)?;
                Ok(bool_or_null(match op {
                    BinOp::And => match (x, y) {
                        (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    },
                    BinOp::Or => match (x, y) {
                        (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    },
                    _ => x.zip(y).map(|(p, q)| p != q),
                }))
            }
            BinOp::Eq => Ok(bool_or_null(equal(&ev(a)?, &ev(b)?))),
            BinOp::Ne => Ok(bool_or_null(equal(&ev(a)?, &ev(b)?).map(|e| !e))),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let o = compare(&ev(a)?, &ev(b)?);
                Ok(bool_or_null(o.map(|o| match o {
                    Order::Unordered => false,
                    Order::Is(o) => match op {
                        BinOp::Lt => o == Ordering::Less,
                        BinOp::Le => o != Ordering::Greater,
                        BinOp::Gt => o == Ordering::Greater,
                        _ => o != Ordering::Less,
                    },
                })))
            }
            BinOp::In => {
                let x = ev(a)?;
                match ev(b)? {
                    V::Null => Ok(V::Null),
                    V::List(items) => {
                        let mut unknown = false;
                        for item in &items {
                            match equal(&x, item) {
                                Some(true) => return Ok(V::Bool(true)),
                                None => unknown = true,
                                Some(false) => {}
                            }
                        }
                        Ok(if unknown { V::Null } else { V::Bool(false) })
                    }
                    other => Err(err(format!("IN needs a list, got a {}", other.type_name()))),
                }
            }
            BinOp::StartsWith | BinOp::EndsWith | BinOp::Contains => match (ev(a)?, ev(b)?) {
                (V::Str(x), V::Str(y)) => Ok(V::Bool(match op {
                    BinOp::StartsWith => x.starts_with(&*y),
                    BinOp::EndsWith => x.ends_with(&*y),
                    _ => x.contains(&*y),
                })),
                _ => Ok(V::Null),
            },
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                arithmetic(op, ev(a)?, ev(b)?)
            }
        }
    }

    fn function(&self, name: &str, args: Vec<V>) -> Result<V> {
        let arity = |n: usize| -> Result<()> {
            if args.len() == n {
                Ok(())
            } else {
                Err(err(format!(
                    "{name}() takes {n} argument(s), got {}",
                    args.len()
                )))
            }
        };
        let node = |v: &V| -> Result<u32> {
            match v {
                V::Node(n) => Ok(*n),
                other => Err(err(format!(
                    "{name}() needs a node, got a {}",
                    other.type_name()
                ))),
            }
        };
        let edge = |v: &V| -> Result<(u32, u32)> {
            match v {
                V::Edge(u, w) => Ok((*u, *w)),
                other => Err(err(format!(
                    "{name}() needs a relationship, got a {}",
                    other.type_name()
                ))),
            }
        };
        if name == "coalesce" {
            return Ok(args
                .into_iter()
                .find(|v| !matches!(v, V::Null))
                .unwrap_or(V::Null));
        }
        if name == "range" {
            if !(2..=3).contains(&args.len()) {
                return Err(err("range() takes 2 or 3 arguments"));
            }
            let int = |v: &V| match v {
                V::Int(i) => Ok(*i),
                other => Err(err(format!(
                    "range() needs integers, got a {}",
                    other.type_name()
                ))),
            };
            let (start, end) = (int(&args[0])?, int(&args[1])?);
            let step = if args.len() == 3 { int(&args[2])? } else { 1 };
            if step == 0 {
                return Err(err("range() step must not be zero"));
            }
            // The distance to the end in the direction of the step.
            let (gap, stride) = if step > 0 {
                (end as i128 - start as i128, step as i128)
            } else {
                (start as i128 - end as i128, -(step as i128))
            };
            if gap < 0 {
                return Ok(V::List(Vec::new()));
            }
            let count = gap / stride + 1;
            if count > 10_000_000 {
                return Err(err("range() would produce more than 10,000,000 values"));
            }
            return Ok(V::List(
                (0..count)
                    .map(|k| V::Int((start as i128 + k * step as i128) as i64))
                    .collect(),
            ));
        }
        arity(1)?;
        let x = &args[0];
        if matches!(x, V::Null) && name != "tostring" {
            return Ok(V::Null);
        }
        let g = self.g;
        Ok(match name {
            "id" => match x {
                V::Node(n) => V::Str(g.ids[*n as usize].clone()),
                V::Edge(..) => V::from_value(&self.to_value(x)),
                other => {
                    return Err(err(format!(
                        "id() needs a node or a relationship, got a {}",
                        other.type_name()
                    )));
                }
            },
            "weight" => {
                let (u, w) = edge(x)?;
                let weight = self.edge_weight(u, w);
                V::Int(i64::try_from(weight).map_err(|_| err("weight() above 2**63 - 1"))?)
            }
            "startnode" => V::Node(edge(x)?.0),
            "endnode" => V::Node(edge(x)?.1),
            "type" => {
                let (u, w) = edge(x)?;
                self.edge_attrs(u, w)
                    .and_then(|m| m.get("type"))
                    .map_or(V::Null, V::from_value)
            }
            "labels" => V::List(
                labels(self.node_attrs(node(x)?))
                    .into_iter()
                    .map(V::Str)
                    .collect(),
            ),
            "properties" => match x {
                V::Node(n) => attrs_map(self.node_attrs(*n)),
                V::Edge(u, w) => attrs_map(self.edge_attrs(*u, *w)),
                V::Map(_) => x.clone(),
                other => {
                    return Err(err(format!(
                        "properties() needs a node, a relationship or a map, got a {}",
                        other.type_name()
                    )));
                }
            },
            "keys" => {
                let map = match x {
                    V::Node(n) => attrs_map(self.node_attrs(*n)),
                    V::Edge(u, w) => attrs_map(self.edge_attrs(*u, *w)),
                    V::Map(_) => x.clone(),
                    other => {
                        return Err(err(format!(
                            "keys() needs a node, a relationship or a map, got a {}",
                            other.type_name()
                        )));
                    }
                };
                let V::Map(map) = map else { unreachable!() };
                V::List(map.into_keys().map(V::Str).collect())
            }
            "degree" => {
                let n = node(x)? as usize;
                let d = if g.directed {
                    g.out(n).len() + g.inc(n).len()
                } else {
                    g.out(n).len()
                };
                V::Int(d as i64)
            }
            "out_degree" | "outdegree" => V::Int(g.out(node(x)? as usize).len() as i64),
            "in_degree" | "indegree" => V::Int(g.inc(node(x)? as usize).len() as i64),
            "size" | "length" => match x {
                V::List(items) => V::Int(items.len() as i64),
                V::Str(s) => V::Int(s.chars().count() as i64),
                V::Map(m) => V::Int(m.len() as i64),
                other => {
                    return Err(err(format!(
                        "{name}() needs a list, a string or a map, got a {}",
                        other.type_name()
                    )));
                }
            },
            "head" | "last" => match x {
                V::List(items) => (if name == "head" {
                    items.first()
                } else {
                    items.last()
                })
                .cloned()
                .unwrap_or(V::Null),
                other => {
                    return Err(err(format!(
                        "{name}() needs a list, got a {}",
                        other.type_name()
                    )));
                }
            },
            "tail" => match x {
                V::List(items) => V::List(items.iter().skip(1).cloned().collect()),
                other => {
                    return Err(err(format!(
                        "tail() needs a list, got a {}",
                        other.type_name()
                    )));
                }
            },
            "reverse" => match x {
                V::List(items) => V::List(items.iter().rev().cloned().collect()),
                V::Str(s) => V::Str(s.chars().rev().collect::<String>().into()),
                other => {
                    return Err(err(format!(
                        "reverse() needs a list or a string, got a {}",
                        other.type_name()
                    )));
                }
            },
            "abs" => match x {
                V::Int(i) => V::Int(i.checked_abs().ok_or_else(|| err("integer overflow"))?),
                V::Float(f) => V::Float(f.abs()),
                other => {
                    return Err(err(format!(
                        "abs() needs a number, got a {}",
                        other.type_name()
                    )));
                }
            },
            "sign" => match x {
                V::Int(i) => V::Int(i.signum()),
                V::Float(f) => V::Int(if *f > 0.0 {
                    1
                } else if *f < 0.0 {
                    -1
                } else {
                    0
                }),
                other => {
                    return Err(err(format!(
                        "sign() needs a number, got a {}",
                        other.type_name()
                    )));
                }
            },
            "ceil" | "floor" | "round" | "sqrt" | "exp" | "log" => {
                let f = x.number().ok_or_else(|| {
                    err(format!("{name}() needs a number, got a {}", x.type_name()))
                })?;
                V::Float(match name {
                    "ceil" => f.ceil(),
                    "floor" => f.floor(),
                    "round" => f.round(),
                    "sqrt" => f.sqrt(),
                    "exp" => f.exp(),
                    _ => f.ln(),
                })
            }
            "tointeger" => match x {
                V::Int(_) => x.clone(),
                V::Float(f) => float_to_int(*f).map_or(V::Null, V::Int),
                V::Str(s) => s.trim().parse::<i64>().map_or_else(
                    |_| {
                        s.trim()
                            .parse::<f64>()
                            .ok()
                            .and_then(float_to_int)
                            .map_or(V::Null, V::Int)
                    },
                    V::Int,
                ),
                V::Bool(b) => V::Int(i64::from(*b)),
                _ => V::Null,
            },
            "tofloat" => match x {
                V::Int(i) => V::Float(*i as f64),
                V::Float(_) => x.clone(),
                V::Str(s) => s.trim().parse::<f64>().map_or(V::Null, V::Float),
                _ => V::Null,
            },
            "tostring" => match x {
                V::Null => V::Null,
                V::Str(_) => x.clone(),
                V::Int(i) => V::Str(i.to_string().into()),
                V::Float(f) => V::Str(format!("{f:?}").into()),
                V::Bool(b) => V::Str(b.to_string().into()),
                V::Node(n) => V::Str(g.ids[*n as usize].clone()),
                other => {
                    return Err(err(format!(
                        "toString() cannot convert a {}",
                        other.type_name()
                    )));
                }
            },
            "tolower" | "toupper" | "trim" => match x {
                V::Str(s) => V::Str(
                    match name {
                        "tolower" => s.to_lowercase(),
                        "toupper" => s.to_uppercase(),
                        _ => s.trim().to_owned(),
                    }
                    .into(),
                ),
                other => {
                    return Err(err(format!(
                        "{name}() needs a string, got a {}",
                        other.type_name()
                    )));
                }
            },
            other => return Err(err(format!("unknown function {other}()"))),
        })
    }

    fn aggregate(
        &self,
        name: &str,
        distinct: bool,
        star: bool,
        args: &[Expr],
        rows: &[&Row],
        scope: &Scope<'_>,
    ) -> Result<V> {
        if star {
            if name != "count" || !args.is_empty() {
                return Err(err("only count(*) takes *"));
            }
            return Ok(V::Int(rows.len() as i64));
        }
        if args.len() != 1 {
            return Err(err(format!(
                "{name}() takes 1 argument, got {}",
                args.len()
            )));
        }
        if has_aggregate(&args[0]) {
            return Err(err("aggregates cannot be nested"));
        }
        let mut values = Vec::with_capacity(rows.len());
        for row in rows {
            let inner = Scope {
                row,
                aliases: scope.aliases,
            };
            let v = self.eval(&args[0], &inner, None)?;
            if !matches!(v, V::Null) {
                values.push(v);
            }
        }
        if distinct {
            let mut seen = BTreeSet::new();
            values.retain(|v| seen.insert(Key(vec![v.clone()])));
        }
        Ok(match name {
            "count" => V::Int(values.len() as i64),
            "collect" => V::List(values),
            "min" => values.into_iter().min_by(cmp_total).unwrap_or(V::Null),
            "max" => values.into_iter().max_by(cmp_total).unwrap_or(V::Null),
            "sum" | "avg" => {
                // Integers are added exactly (an i128 holds any realistic number of i64 values),
                // floats on their own, so that integer cancellation is never lost to rounding.
                let mut ints: i128 = 0;
                let mut floats = 0.0;
                let mut any_float = false;
                for v in &values {
                    match v {
                        V::Int(i) => {
                            ints = ints
                                .checked_add(i128::from(*i))
                                .ok_or_else(|| err(format!("{name}() overflows")))?;
                        }
                        V::Float(f) => {
                            any_float = true;
                            floats += f;
                        }
                        other => {
                            return Err(err(format!(
                                "{name}() needs numbers, got a {}",
                                other.type_name()
                            )));
                        }
                    }
                }
                if name == "avg" {
                    if values.is_empty() {
                        return Ok(V::Null);
                    }
                    let n = values.len() as f64;
                    let mean = (ints as f64 + floats) / n;
                    let finite = values
                        .iter()
                        .all(|v| !matches!(v, V::Float(f) if !f.is_finite()));
                    if mean.is_finite() || !finite {
                        V::Float(mean)
                    } else {
                        // The total of finite values overflowed: add the values divided by n.
                        let scaled: f64 = values
                            .iter()
                            .map(|v| match v {
                                V::Float(f) => f / n,
                                _ => 0.0,
                            })
                            .sum();
                        V::Float(ints as f64 / n + scaled)
                    }
                } else if any_float {
                    V::Float(ints as f64 + floats)
                } else {
                    V::Int(i64::try_from(ints).map_err(|_| err("sum() overflows 64-bit integers"))?)
                }
            }
            _ => unreachable!("aggregate names are checked"),
        })
    }
}

fn labels(attrs: Option<&Arc<Attrs>>) -> Vec<Arc<str>> {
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

fn attrs_map(attrs: Option<&Arc<Attrs>>) -> V {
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

fn arithmetic(op: BinOp, a: V, b: V) -> Result<V> {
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

/// A depth-first search frame: a node, its neighbors and edges, and the next one to try.
type Frame = (u32, Vec<(u32, (u32, u32))>, usize);

/// One step of a pattern: the first node, or a relationship and the node after it.
enum Step<'q> {
    Start(&'q NodePat),
    Expand(&'q RelPat, &'q NodePat),
}

/// The plan of one `MATCH` clause.
struct ClausePlan<'q> {
    steps: Vec<Step<'q>>,
    /// `WHERE` conjuncts to check once the variables bound by step `i` are known
    /// (`before`: before the first step).
    before: Vec<&'q Expr>,
    after: Vec<Vec<&'q Expr>>,
}

fn conjuncts<'q>(e: &'q Expr, out: &mut Vec<&'q Expr>) {
    match e {
        Expr::Binary(BinOp::And, a, b) => {
            conjuncts(a, out);
            conjuncts(b, out);
        }
        other => out.push(other),
    }
}

/// Finds the matches of every `MATCH` clause in one depth-first search: a row that completes a
/// clause continues into the next, so no clause's matches are collected in between.
struct Matcher<'c, 'a, 'q> {
    cx: &'c Cx<'a>,
    plans: &'c [ClausePlan<'q>],
    /// The complete rows kept.
    out: Vec<Row>,
    /// Per clause, the edges bound in it so far, the edges of the variable-length trail being
    /// extended included (relationship uniqueness): `O(1)` to test, add and remove.
    used: Vec<HashSet<(u32, u32)>>,
    /// Complete rows still to drop before `out` keeps any (a streamed `SKIP`).
    skip: usize,
    /// Complete rows to keep at most (a streamed `LIMIT`): the search stops once `out` has them.
    limit: Option<usize>,
}

impl Matcher<'_, '_, '_> {
    fn slot(&self, var: &Option<String>) -> Option<usize> {
        var.as_ref().map(|v| self.cx.slots[v])
    }

    /// Whether every row wanted has been found.
    fn done(&self) -> bool {
        self.limit.is_some_and(|l| self.out.len() >= l)
    }

    /// Starts clause `c` on `row`, or keeps `row` after the last clause.
    fn enter(&mut self, c: usize, row: &mut Row) -> Result<()> {
        let plans = self.plans;
        match plans.get(c) {
            Some(plan) => {
                if self.holds(&plan.before, row)? {
                    self.step(c, 0, 0, row)?;
                }
            }
            None => {
                if self.skip > 0 {
                    self.skip -= 1;
                } else {
                    #[cfg(test)]
                    tests::count_kept();
                    self.out.push(row.clone());
                }
            }
        }
        Ok(())
    }

    fn holds(&self, conditions: &[&Expr], row: &Row) -> Result<bool> {
        let scope = Scope { row, aliases: None };
        for c in conditions {
            if truth(&self.cx.eval(c, &scope, None)?, "WHERE")? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn node_fits(&self, pat: &NodePat, v: u32, row: &Row) -> Result<bool> {
        let attrs = self.cx.node_attrs(v);
        if !pat.labels.is_empty() {
            let have = labels(attrs);
            if !pat.labels.iter().all(|l| have.iter().any(|h| **h == **l)) {
                return Ok(false);
            }
        }
        let scope = Scope { row, aliases: None };
        for (key, expr) in &pat.props {
            let want = self.cx.eval(expr, &scope, None)?;
            let have = attrs
                .and_then(|m| m.get(key.as_str()))
                .map_or(V::Null, V::from_value);
            if equal(&have, &want) != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn edge_fits(&self, pat: &RelPat, tail: u32, head: u32, row: &Row) -> Result<bool> {
        let attrs = self.cx.edge_attrs(tail, head);
        if !pat.types.is_empty() {
            let ok = matches!(attrs.and_then(|m| m.get("type")), Some(Value::Str(t)) if pat.types.iter().any(|x| **x == **t));
            if !ok {
                return Ok(false);
            }
        }
        let scope = Scope { row, aliases: None };
        for (key, expr) in &pat.props {
            let want = self.cx.eval(expr, &scope, None)?;
            let have = attrs
                .and_then(|m| m.get(key.as_str()))
                .map_or(V::Null, V::from_value);
            if equal(&have, &want) != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Neighbors of `v` along `dir` as `(next node, edge as (tail, head))`, in neighbor ID order
    /// (on a directed graph, `Both` merges the outgoing and incoming arcs, the outgoing one
    /// first for antiparallel arcs, and lists a self-loop once).
    fn neighbors(&self, v: u32, dir: Dir) -> Vec<(u32, (u32, u32))> {
        let g = self.cx.g;
        let vi = v as usize;
        if !g.directed {
            return g
                .out(vi)
                .iter()
                .map(|&n| (n, (v.min(n), v.max(n))))
                .collect();
        }
        match dir {
            Dir::Out => g.out(vi).iter().map(|&n| (n, (v, n))).collect(),
            Dir::In => g.inc(vi).iter().map(|&n| (n, (n, v))).collect(),
            Dir::Both => {
                let (outs, ins) = (g.out(vi), g.inc(vi));
                let mut out = Vec::with_capacity(outs.len() + ins.len());
                let (mut i, mut j) = (0, 0);
                while i < outs.len() || j < ins.len() {
                    if j == ins.len() || (i < outs.len() && outs[i] <= ins[j]) {
                        out.push((outs[i], (v, outs[i])));
                        i += 1;
                    } else {
                        if ins[j] != v {
                            out.push((ins[j], (ins[j], v)));
                        }
                        j += 1;
                    }
                }
                out
            }
        }
    }

    /// Binds `slot` to `value` in `row`, or checks it against an earlier binding.
    fn bind(row: &mut Row, slot: Option<usize>, value: V) -> Option<Option<V>> {
        let Some(s) = slot else {
            return Some(None);
        };
        match &row[s] {
            Some(existing) => {
                (equal(existing, &value) == Some(true)).then_some(Some(existing.clone()))
            }
            None => {
                row[s] = Some(value);
                Some(None)
            }
        }
    }

    /// Continues clause `c` on `row` at step `i` (`cur` is the node the previous step reached);
    /// past the clause's last step, the next clause starts.
    fn step(&mut self, c: usize, i: usize, cur: u32, row: &mut Row) -> Result<()> {
        let plans = self.plans;
        let plan = &plans[c];
        if i == plan.steps.len() {
            return self.enter(c + 1, row);
        }
        match &plan.steps[i] {
            Step::Start(pat) => {
                let slot = self.slot(&pat.var);
                let candidates = match slot.and_then(|s| row[s].clone()) {
                    Some(V::Node(n)) => n as usize..n as usize + 1,
                    Some(other) => {
                        return Err(err(format!(
                            "variable `{}` is a {}, not a node",
                            pat.var.as_deref().unwrap_or(""),
                            other.type_name()
                        )));
                    }
                    None => 0..self.cx.g.n(),
                };
                for v in candidates {
                    if self.done() {
                        break;
                    }
                    self.try_node(c, i, pat, slot, v as u32, row)?;
                }
                Ok(())
            }
            Step::Expand(rel, pat) => match rel.hops {
                None => {
                    for (next, (tail, head)) in self.neighbors(cur, rel.dir) {
                        if self.done() {
                            break;
                        }
                        if self.used[c].contains(&(tail, head))
                            || !self.edge_fits(rel, tail, head, row)?
                        {
                            continue;
                        }
                        let rel_slot = self.slot(&rel.var);
                        let Some(previous) = Self::bind(row, rel_slot, V::Edge(tail, head)) else {
                            continue;
                        };
                        self.used[c].insert((tail, head));
                        let node_slot = self.slot(&pat.var);
                        let outcome = self.try_node(c, i, pat, node_slot, next, row);
                        self.used[c].remove(&(tail, head));
                        if let (Some(s), None) = (rel_slot, previous) {
                            row[s] = None;
                        }
                        outcome?;
                    }
                    Ok(())
                }
                Some((min, max)) => self.expand_variable(c, i, rel, pat, cur, min, max, row),
            },
        }
    }

    /// Checks node `v` against the pattern, binds it, checks the conditions of step `i` of
    /// clause `c` and continues with the next step.
    fn try_node(
        &mut self,
        c: usize,
        i: usize,
        pat: &NodePat,
        slot: Option<usize>,
        v: u32,
        row: &mut Row,
    ) -> Result<()> {
        #[cfg(test)]
        tests::count_tried();
        if !self.node_fits(pat, v, row)? {
            return Ok(());
        }
        let Some(previous) = Self::bind(row, slot, V::Node(v)) else {
            return Ok(());
        };
        let plans = self.plans;
        let outcome = if self.holds(&plans[c].after[i], row)? {
            self.step(c, i + 1, v, row)
        } else {
            Ok(())
        };
        if let (Some(s), None) = (slot, previous) {
            row[s] = None;
        }
        outcome
    }

    /// Trails of `min..=max` edges from `start` (no edge twice, none bound elsewhere in clause
    /// `c`), depth first with an explicit stack. The bounds stay 64-bit: a trail uses each
    /// edge at most once, so a minimum above the number of edges matches nothing and a larger
    /// maximum changes nothing.
    #[allow(clippy::too_many_arguments)]
    fn expand_variable(
        &mut self,
        c: usize,
        i: usize,
        rel: &RelPat,
        pat: &NodePat,
        start: u32,
        min: u64,
        max: Option<u64>,
        row: &mut Row,
    ) -> Result<()> {
        if min > self.cx.g.edges as u64 {
            return Ok(());
        }
        let rel_slot = self.slot(&rel.var);
        let node_slot = self.slot(&pat.var);
        // (node, its neighbors, next neighbor to try)
        let mut stack: Vec<Frame> = Vec::new();
        // The trail being extended. Its edges are in `self.used[c]` too while they are on it, so
        // that testing an edge against both the trail and the rest of the clause is `O(1)`, and
        // the steps after this one see them without a copy.
        let mut path: Vec<(u32, u32)> = Vec::new();
        let visit = |me: &mut Self, path: &[(u32, u32)], end: u32, row: &mut Row| -> Result<()> {
            // Only a relationship variable needs the trail as a value.
            let previous = match rel_slot {
                Some(_) => {
                    #[cfg(test)]
                    tests::count_materialized(path.len());
                    let edges = V::List(path.iter().map(|&(a, b)| V::Edge(a, b)).collect());
                    let Some(previous) = Self::bind(row, rel_slot, edges) else {
                        return Ok(());
                    };
                    previous
                }
                None => None,
            };
            let outcome = me.try_node(c, i, pat, node_slot, end, row);
            if let (Some(s), None) = (rel_slot, previous) {
                row[s] = None;
            }
            outcome
        };
        if min == 0 {
            visit(self, &path, start, row)?;
        }
        if max == Some(0) {
            return Ok(());
        }
        stack.push((start, self.neighbors(start, rel.dir), 0));
        while let Some(top) = stack.last_mut() {
            if self.done() {
                // Every row wanted is found: leave the clause's edges as they were.
                for edge in &path {
                    self.used[c].remove(edge);
                }
                break;
            }
            let (_, ref neighbors, ref mut k) = *top;
            if *k == neighbors.len() {
                stack.pop();
                if let Some(edge) = path.pop() {
                    self.used[c].remove(&edge);
                }
                continue;
            }
            let (next, edge) = neighbors[*k];
            *k += 1;
            if self.used[c].contains(&edge) || !self.edge_fits(rel, edge.0, edge.1, row)? {
                continue;
            }
            path.push(edge);
            self.used[c].insert(edge);
            let len = path.len() as u64;
            if len >= min {
                visit(self, &path, next, row)?;
            }
            if max.is_none_or(|m| len < m) {
                let around = self.neighbors(next, rel.dir);
                stack.push((next, around, 0));
            } else {
                path.pop();
                self.used[c].remove(&edge);
            }
        }
        Ok(())
    }
}

/// Runs a parsed query (see [`super::query`]).
pub(crate) fn run(
    snapshot: &Snapshot,
    q: &Query,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult> {
    // Results are read by column name (and rows as name-to-value maps), so names are unique.
    let mut columns: HashSet<&str> = HashSet::new();
    for (_, name) in &q.ret.items {
        if !columns.insert(name) {
            return Err(err(format!(
                "two RETURN items are named `{name}`; give them different names with AS"
            )));
        }
    }
    // Parameters and function calls are checked before anything runs, so that a missing
    // parameter or a malformed call is an error whether or not any row reaches it.
    let all = expressions(q);
    if let Some(name) = all.iter().find_map(|e| missing_param(e, params)) {
        return Err(err(format!("missing parameter ${name}")));
    }
    all.into_iter().try_for_each(check_functions)?;
    let g = snapshot.frozen();
    // Slots: every pattern variable, in order of first appearance.
    let mut slots: HashMap<String, usize> = HashMap::new();
    let mut names: Vec<String> = Vec::new();
    let mut kinds: HashMap<String, &'static str> = HashMap::new();
    let mut declare = |var: &Option<String>, kind: &'static str| -> Result<()> {
        if let Some(v) = var {
            if let Some(previous) = kinds.insert(v.clone(), kind)
                && previous != kind
            {
                return Err(err(format!(
                    "variable `{v}` is used both as a {previous} and as a {kind}"
                )));
            }
            if !slots.contains_key(v) {
                slots.insert(v.clone(), names.len());
                names.push(v.clone());
            }
        }
        Ok(())
    };
    for clause in &q.matches {
        for p in &clause.patterns {
            declare(&p.start.var, "node")?;
            for (rel, node) in &p.steps {
                declare(
                    &rel.var,
                    if rel.hops.is_some() {
                        "path"
                    } else {
                        "relationship"
                    },
                )?;
                declare(&node.var, "node")?;
            }
        }
    }
    let cx = Cx {
        snapshot,
        g: &g,
        params,
        slots,
    };
    let empty: Row = vec![None; names.len()];
    // Unknown variables are errors before anything runs.
    let check = |e: &Expr, extra: &[&str]| -> Result<()> {
        check_functions(e)?;
        let mut vars = Vec::new();
        variables(e, &mut vars);
        match vars
            .into_iter()
            .find(|v| !cx.slots.contains_key(*v) && !extra.contains(v))
        {
            Some(v) => Err(err(format!("unknown variable `{v}`"))),
            None => Ok(()),
        }
    };
    let mut plans: Vec<ClausePlan<'_>> = Vec::with_capacity(q.matches.len());
    let mut bound: BTreeSet<usize> = BTreeSet::new();
    for clause in &q.matches {
        let mut steps = Vec::new();
        for p in &clause.patterns {
            steps.push(Step::Start(&p.start));
            for (rel, node) in &p.steps {
                steps.push(Step::Expand(rel, node));
            }
        }
        // Slots each step binds, to place every WHERE conjunct right after its last variable.
        let mut known = bound.clone();
        let mut ready_after: Vec<BTreeSet<usize>> = Vec::new();
        for s in &steps {
            match s {
                Step::Start(n) => {
                    if let Some(v) = &n.var {
                        known.insert(cx.slots[v]);
                    }
                }
                Step::Expand(r, n) => {
                    for v in [&r.var, &n.var].into_iter().flatten() {
                        known.insert(cx.slots[v]);
                    }
                }
            }
            ready_after.push(known.clone());
        }
        for s in &steps {
            let (Step::Start(n) | Step::Expand(_, n)) = s;
            for (_, e) in &n.props {
                check(e, &[])?;
            }
            if let Step::Expand(r, _) = s {
                for (_, e) in &r.props {
                    check(e, &[])?;
                }
            }
        }
        let mut before = Vec::new();
        let mut after: Vec<Vec<&Expr>> = vec![Vec::new(); steps.len()];
        if let Some(filter) = &clause.filter {
            check(filter, &[])?;
            if has_aggregate(filter) {
                return Err(err("aggregates are not allowed in WHERE"));
            }
            let mut parts = Vec::new();
            conjuncts(filter, &mut parts);
            for part in parts {
                let mut vars = Vec::new();
                variables(part, &mut vars);
                let needed: BTreeSet<usize> = vars.iter().map(|v| cx.slots[*v]).collect();
                if needed.is_subset(&bound) {
                    before.push(part);
                } else {
                    let at = ready_after
                        .iter()
                        .position(|k| needed.is_subset(k))
                        .ok_or_else(|| {
                            err("WHERE uses a variable that this MATCH does not bind (it is bound only by a later MATCH)")
                        })?;
                    after[at].push(part);
                }
            }
        }
        bound = known;
        plans.push(ClausePlan {
            steps,
            before,
            after,
        });
    }
    // The page is known before anything is matched. Without ORDER BY, DISTINCT or aggregation,
    // which need every row, the matcher keeps only the rows of the page and stops once it has
    // them; otherwise it keeps every row and the page is taken after sorting or grouping.
    let page = (
        page_count(&cx, &q.ret.skip, "SKIP", &empty)?.unwrap_or(0),
        page_count(&cx, &q.ret.limit, "LIMIT", &empty)?,
    );
    let streamed = !q.ret.distinct
        && q.ret.order.is_empty()
        && !q.ret.items.iter().any(|(e, _)| has_aggregate(e));
    let (skip, limit) = if streamed { page } else { (0, None) };
    let mut matcher = Matcher {
        cx: &cx,
        plans: &plans,
        out: Vec::new(),
        used: vec![HashSet::new(); plans.len()],
        skip,
        limit,
    };
    let mut row = empty.clone();
    if !matcher.done() {
        matcher.enter(0, &mut row)?;
    }
    let rows = matcher.out;
    let page = if streamed { (0, None) } else { page };
    project(&cx, q, &names, rows, page)
}

/// The value of `SKIP` or `LIMIT` (`None` without one): a nonnegative integer.
fn page_count(cx: &Cx<'_>, e: &Option<Expr>, what: &str, empty: &Row) -> Result<Option<usize>> {
    let Some(e) = e else { return Ok(None) };
    let scope = Scope {
        row: empty,
        aliases: None,
    };
    match cx.eval(e, &scope, None)? {
        // No result has more than `usize::MAX` rows, so a larger count (possible where `usize`
        // has 32 bits) means the same as `usize::MAX`.
        V::Int(n) if n >= 0 => Ok(Some(usize::try_from(n).unwrap_or(usize::MAX))),
        other => Err(err(format!(
            "{what} needs a nonnegative integer, got {}",
            match other {
                V::Int(n) => n.to_string(),
                other => format!("a {}", other.type_name()),
            }
        ))),
    }
}

/// The `ORDER BY` expressions, checked before any row is evaluated. Without aggregation or
/// `DISTINCT` they may read the pattern variables and the columns. After aggregation or
/// `DISTINCT` only the returned values are left: subexpressions equal to a `RETURN` item are
/// rewritten to read its column, and any other variable outside an aggregate is an error.
fn sort_keys(
    cx: &Cx<'_>,
    ret: &Return,
    items: &[(Expr, String)],
    columns: &[String],
    aggregating: bool,
) -> Result<Vec<Expr>> {
    let column = |v: &str| columns.iter().any(|c| c == v);
    let mut out = Vec::with_capacity(ret.order.len());
    for (e, _) in &ret.order {
        let mut vars = Vec::new();
        variables(e, &mut vars);
        if let Some(v) = vars
            .iter()
            .find(|v| !cx.slots.contains_key(**v) && !column(v))
        {
            return Err(err(format!("unknown variable `{v}`")));
        }
        if !aggregating && has_aggregate(e) {
            return Err(err(
                "ORDER BY can use aggregates only when a RETURN item aggregates",
            ));
        }
        if !aggregating && !ret.distinct {
            out.push(e.clone());
            continue;
        }
        let e = to_columns(e, items);
        if let Some(v) = ungrouped(&e, &[], &column) {
            return Err(err(format!(
                "after {} ORDER BY can only use the returned columns (or expressions equal to \
                 RETURN items), and `{v}` is not one",
                if aggregating {
                    "aggregation"
                } else {
                    "RETURN DISTINCT"
                }
            )));
        }
        out.push(e);
    }
    Ok(out)
}

/// Evaluates the `RETURN` items over `rows`, then sorts, removes duplicates and takes the page
/// `(skip, limit)`.
fn project(
    cx: &Cx<'_>,
    q: &Query,
    names: &[String],
    rows: Vec<Row>,
    (skip, limit): (usize, Option<usize>),
) -> Result<QueryResult> {
    let ret = &q.ret;
    let star_items: Vec<(Expr, String)>;
    let items: &[(Expr, String)] = if ret.star {
        if names.is_empty() {
            return Err(err("RETURN * needs at least one variable"));
        }
        star_items = names
            .iter()
            .map(|n| (Expr::Var(n.clone()), n.clone()))
            .collect();
        &star_items
    } else {
        &ret.items
    };
    let columns: Vec<String> = items.iter().map(|(_, c)| c.clone()).collect();
    for e in items
        .iter()
        .map(|(e, _)| e)
        .chain(ret.order.iter().map(|(e, _)| e))
    {
        check_functions(e)?;
    }
    for (e, _) in items {
        let mut vars = Vec::new();
        variables(e, &mut vars);
        if let Some(v) = vars.iter().find(|v| !cx.slots.contains_key(**v)) {
            return Err(err(format!("unknown variable `{v}`")));
        }
    }
    let aggregating = items.iter().any(|(e, _)| has_aggregate(e));
    if aggregating {
        // Outside its aggregates, an aggregating item may only read the grouping keys (the items
        // without aggregates): anything else differs between the rows of a group.
        let keys: Vec<&Expr> = items
            .iter()
            .filter(|(e, _)| !has_aggregate(e))
            .map(|(e, _)| e)
            .collect();
        for (e, column) in items.iter().filter(|(e, _)| has_aggregate(e)) {
            if let Some(v) = ungrouped(e, &keys, &|_| false) {
                return Err(err(format!(
                    "RETURN item `{column}` reads `{v}` outside its aggregates, but `{v}` is not \
                     a grouping key; return it as an item of its own, or aggregate it"
                )));
            }
        }
    }
    let order = sort_keys(cx, ret, items, &columns, aggregating)?;
    let empty: Row = vec![None; names.len()];
    // Projected rows with the source rows they came from.
    let mut projected: Vec<(Vec<V>, Vec<usize>)> = Vec::new();
    if aggregating {
        let mut groups: BTreeMap<Key, usize> = BTreeMap::new();
        let mut members: Vec<(Vec<V>, Vec<usize>)> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let scope = Scope { row, aliases: None };
            let key: Vec<V> = items
                .iter()
                .filter(|(e, _)| !has_aggregate(e))
                .map(|(e, _)| cx.eval(e, &scope, None))
                .collect::<Result<_>>()?;
            match groups.get(&Key(key.clone())) {
                Some(&g) => members[g].1.push(r),
                None => {
                    groups.insert(Key(key.clone()), members.len());
                    members.push((key, vec![r]));
                }
            }
        }
        if members.is_empty() && items.iter().all(|(e, _)| has_aggregate(e)) {
            members.push((Vec::new(), Vec::new()));
        }
        for (_, sources) in members {
            let group: Vec<&Row> = sources.iter().map(|&r| &rows[r]).collect();
            let first = group.first().copied().unwrap_or(&empty);
            let scope = Scope {
                row: first,
                aliases: None,
            };
            let values = items
                .iter()
                .map(|(e, _)| cx.eval(e, &scope, Some(&group)))
                .collect::<Result<Vec<_>>>()?;
            projected.push((values, sources));
        }
    } else {
        for (r, row) in rows.iter().enumerate() {
            let scope = Scope { row, aliases: None };
            let values = items
                .iter()
                .map(|(e, _)| cx.eval(e, &scope, None))
                .collect::<Result<Vec<_>>>()?;
            projected.push((values, vec![r]));
        }
    }
    if ret.distinct {
        let mut seen = BTreeSet::new();
        projected.retain(|(values, _)| seen.insert(Key(values.clone())));
    }
    if !order.is_empty() {
        // After aggregation or DISTINCT the sort keys read only the returned columns (and the
        // aggregates of each group); otherwise they read the row as well.
        let projection_only = aggregating || ret.distinct;
        let mut keyed = Vec::with_capacity(projected.len());
        for (values, sources) in projected {
            let aliases: HashMap<String, V> = columns
                .iter()
                .cloned()
                .zip(values.iter().cloned())
                .collect();
            let group: Vec<&Row> = sources.iter().map(|&r| &rows[r]).collect();
            let row = match group.first() {
                Some(&first) if !projection_only => first,
                _ => &empty,
            };
            let scope = Scope {
                row,
                aliases: Some(&aliases),
            };
            let keys = order
                .iter()
                .map(|e| cx.eval(e, &scope, aggregating.then_some(&group[..])))
                .collect::<Result<Vec<_>>>()?;
            keyed.push((keys, values, sources));
        }
        keyed.sort_by(|a, b| {
            for (k, (_, desc)) in ret.order.iter().enumerate() {
                let o = cmp_total(&a.0[k], &b.0[k]);
                let o = if *desc { o.reverse() } else { o };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
        projected = keyed.into_iter().map(|(_, v, s)| (v, s)).collect();
    }
    let rows = projected
        .into_iter()
        .skip(skip)
        .take(limit.unwrap_or(usize::MAX))
        .map(|(values, _)| values.iter().map(|v| cx.to_value(v)).collect())
        .collect();
    Ok(QueryResult { columns, rows })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use crate::graph::Graph;

    thread_local! {
        static MATERIALIZED: Cell<usize> = const { Cell::new(0) };
        static TRIED: Cell<usize> = const { Cell::new(0) };
        static KEPT: Cell<usize> = const { Cell::new(0) };
    }

    /// Counts the trail edges copied into relationship values.
    pub(super) fn count_materialized(edges: usize) {
        MATERIALIZED.with(|m| m.set(m.get() + edges));
    }

    /// Counts the candidate nodes that pattern steps try.
    pub(super) fn count_tried() {
        TRIED.with(|t| t.set(t.get() + 1));
    }

    /// Counts the complete rows kept for `RETURN`.
    pub(super) fn count_kept() {
        KEPT.with(|k| k.set(k.get() + 1));
    }

    #[test]
    fn a_page_stops_the_search_once_complete() {
        let n = 100;
        let ids: Vec<String> = (0..n).map(|i| format!("v{i:03}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        let snap = g.commit("chain");
        // (rows returned, nodes tried, rows kept for RETURN)
        let run = |text: &str| {
            TRIED.with(|t| t.set(0));
            KEPT.with(|k| k.set(0));
            let params = BTreeMap::from([("k".to_string(), crate::attrs::Value::Int(3))]);
            let rows = crate::query::query(&snap, text, &params)
                .unwrap()
                .rows
                .len();
            (rows, TRIED.with(Cell::get), KEPT.with(Cell::get))
        };
        assert_eq!(run("MATCH (n) RETURN n"), (n, n, n));
        assert_eq!(run("MATCH (n) RETURN n LIMIT 1"), (1, 1, 1));
        assert_eq!(run("MATCH (n) RETURN n LIMIT 0"), (0, 0, 0));
        assert_eq!(run("MATCH (n) RETURN n LIMIT $k"), (3, 3, 3));
        // Skipped rows are found but not kept.
        assert_eq!(run("MATCH (n) RETURN n SKIP 5 LIMIT 2"), (2, 7, 2));
        assert_eq!(run("MATCH (n) RETURN n SKIP 98"), (2, n, 2));
        assert_eq!(run("MATCH (n) RETURN n SKIP 200 LIMIT 1"), (0, n, 0));
        // Later clauses continue each row of earlier ones instead of waiting for all of them.
        assert_eq!(run("MATCH (a) MATCH (b) RETURN a, b LIMIT 1"), (1, 2, 1));
        assert_eq!(run("MATCH (a), (b) RETURN a, b LIMIT 1"), (1, 2, 1));
        assert_eq!(run("MATCH (a)-[*]->(b) RETURN a, b LIMIT 1"), (1, 2, 1));
        assert_eq!(run("MATCH (a)-->(b) RETURN a, b LIMIT 1"), (1, 2, 1));
        // Sorting, removing duplicates and aggregating need every row.
        assert_eq!(run("MATCH (n) RETURN n ORDER BY n LIMIT 1"), (1, n, n));
        assert_eq!(run("MATCH (n) RETURN DISTINCT n LIMIT 1"), (1, n, n));
        assert_eq!(run("MATCH (n) RETURN count(*) LIMIT 1"), (1, n, n));
    }

    #[test]
    fn anonymous_trails_copy_no_prefix() {
        let n = 300;
        let ids: Vec<String> = (0..=n).map(|i| format!("v{i:04}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        let snap = g.commit("chain");
        let run = |text: String| {
            MATERIALIZED.with(|m| m.set(0));
            let rows = crate::query::query(&snap, &text, &BTreeMap::new())
                .unwrap()
                .rows
                .len();
            (rows, MATERIALIZED.with(Cell::get))
        };
        // n trails, one per length; an anonymous pattern needs none of them as a value.
        let anonymous = format!("MATCH (s)-[*1..{n}]->(t) WHERE id(s) = 'v0000' RETURN t");
        assert_eq!(run(anonymous), (n, 0));
        // A relationship variable needs each trail: 1 + 2 + ... + n edges.
        let named = format!("MATCH (s)-[p*1..{n}]->(t) WHERE id(s) = 'v0000' RETURN t");
        assert_eq!(run(named), (n, n * (n + 1) / 2));
    }
}
