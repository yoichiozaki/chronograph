//! Evaluation of expressions on rows (see the [module docs](super)).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::analysis::{has_aggregate, is_aggregate};
use super::exec::{Program, Row};
use super::syntax::{BinOp, Expr, Quantifier};
use super::value::{
    Key, Order, Slots, V, arithmetic, attrs_map, bool_or_null, cmp_with, compare, equal, err,
    float_to_int, labels, truth,
};
use super::view::GraphView;
use crate::attrs::Value;
use crate::error::Result;
use std::cmp::Ordering;

/// Evaluation context of one statement on one graph view.
pub(crate) struct Cx<'a, G> {
    pub(crate) view: &'a G,
    pub(crate) params: &'a BTreeMap<String, Value>,
    /// The planned statement (its subqueries); `None` where no subquery can run.
    pub(crate) program: Option<&'a Program<'a>>,
}

/// A variable bound by a list comprehension or quantifier, innermost first.
pub(crate) struct Local<'r> {
    pub(crate) name: &'r str,
    pub(crate) value: V,
    pub(crate) outer: Option<&'r Local<'r>>,
}

/// Names visible while evaluating: comprehension variables, then (after a projection) column
/// aliases, then the variables of the row.
#[derive(Clone, Copy)]
pub(crate) struct Scope<'r> {
    pub(crate) row: &'r [Option<V>],
    pub(crate) slots: &'r Slots,
    pub(crate) aliases: Option<&'r HashMap<String, V>>,
    pub(crate) locals: Option<&'r Local<'r>>,
}

impl<'r> Scope<'r> {
    pub(crate) fn new(row: &'r [Option<V>], slots: &'r Slots) -> Self {
        Scope {
            row,
            slots,
            aliases: None,
            locals: None,
        }
    }

    /// The value of variable `name`: `Ok(None)` while it is unbound, `Err` if no such variable
    /// is in scope.
    #[inline]
    pub(crate) fn lookup(&self, name: &str) -> Result<Option<V>> {
        let mut local = self.locals;
        while let Some(l) = local {
            if l.name == name {
                return Ok(Some(l.value.clone()));
            }
            local = l.outer;
        }
        if let Some(v) = self.aliases.and_then(|a| a.get(name)) {
            return Ok(Some(v.clone()));
        }
        let slot = *self
            .slots
            .get(name)
            .ok_or_else(|| err(format!("unknown variable `{name}`")))?;
        Ok(self.row.get(slot).and_then(Option::as_ref).cloned())
    }
}

/// `Order::Is(o)` for an `Ordering` between two values sorted with `cmp_with`.
fn ordering<G: GraphView>(view: &G, a: &V, b: &V) -> Ordering {
    cmp_with(a, b, &|x, y| view.node_order(x, y))
}

impl<'a, G: GraphView> Cx<'a, G> {
    /// The total order of `ORDER BY`, `min` and `max` (nodes in ID order).
    pub(crate) fn order(&self, a: &V, b: &V) -> Ordering {
        ordering(self.view, a, b)
    }

    pub(crate) fn to_value(&self, v: &V) -> Value {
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
            V::Node(n) => Value::Str(self.view.id(*n).clone()),
            V::Edge(u, w) => Value::from(vec![
                Value::Str(self.view.id(*u).clone()),
                Value::Str(self.view.id(*w).clone()),
            ]),
        }
    }

    /// The value of `e` in `scope`; `group` holds the rows of the group when aggregates are
    /// allowed. The common cheap expressions are handled here, everything else out of line, so
    /// that the recursion over small expressions stays cheap.
    pub(crate) fn eval(&self, e: &Expr, scope: &Scope<'_>, group: Option<&[&Row]>) -> Result<V> {
        match e {
            Expr::Lit(value) => Ok(V::from_value(value)),
            Expr::Var(name) => {
                if scope.locals.is_none()
                    && scope.aliases.is_none()
                    && let Some(&slot) = scope.slots.get(name.as_str())
                    && let Some(Some(v)) = scope.row.get(slot)
                {
                    return Ok(v.clone());
                }
                self.var(name, scope)
            }
            Expr::Prop(x, key) => {
                let base = self.eval(x, scope, group)?;
                let attrs = match &base {
                    V::Node(n) => self.view.node_attrs(*n),
                    V::Edge(u, w) => self.view.edge_attrs(*u, *w),
                    _ => return self.prop_of_value(base, key),
                };
                Ok(attrs
                    .and_then(|m| m.get(key.as_str()))
                    .map_or(V::Null, V::from_value))
            }
            Expr::Binary(op, a, b) => self.binary(*op, a, b, scope, group),
            _ => self.eval_other(e, scope, group),
        }
    }

    /// A variable that is not a bound slot of the row: a comprehension variable, a column
    /// alias, an unbound slot (an error) or an unknown name (an error).
    #[inline(never)]
    fn var(&self, name: &str, scope: &Scope<'_>) -> Result<V> {
        match scope.lookup(name)? {
            Some(v) => Ok(v),
            None => Err(err(format!("variable `{name}` is used before it is bound"))),
        }
    }

    /// `x.key` of a value that is not a node or a relationship.
    #[inline(never)]
    fn prop_of_value(&self, base: V, key: &str) -> Result<V> {
        match base {
            V::Null => Ok(V::Null),
            V::Map(map) => Ok(map.get(key).cloned().unwrap_or(V::Null)),
            other => Err(err(format!(
                "cannot read property `{key}` of a {}",
                other.type_name()
            ))),
        }
    }

    /// The expressions that `eval` does not handle itself.
    #[inline(never)]
    fn eval_other(&self, e: &Expr, scope: &Scope<'_>, group: Option<&[&Row]>) -> Result<V> {
        let ev = |x: &Expr| self.eval(x, scope, group);
        Ok(match e {
            Expr::Lit(_) | Expr::Var(_) | Expr::Prop(..) | Expr::Binary(..) => {
                return self.eval(e, scope, group);
            }
            Expr::Null => V::Null,
            Expr::Param(name) => match self.params.get(name) {
                Some(value) => V::from_value(value),
                None => return Err(err(format!("missing parameter ${name}"))),
            },
            Expr::Index(x, i) => self.index(ev(x)?, ev(i)?)?,
            Expr::Slice(x, from, to) => self.slice(x, from, to, scope, group)?,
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
            Expr::HasLabels(x, wanted) => match ev(x)? {
                V::Null => V::Null,
                V::Node(n) => {
                    let have = labels(self.view.node_attrs(n));
                    V::Bool(wanted.iter().all(|l| have.iter().any(|h| **h == **l)))
                }
                other => {
                    return Err(err(format!(
                        "a label test needs a node, got a {}",
                        other.type_name()
                    )));
                }
            },
            Expr::Case { .. } => self.case(e, scope, group)?,
            Expr::ListComp { .. } | Expr::Quantified { .. } => self.over_list(e, scope, group)?,
            Expr::Exists(k) => V::Bool(super::exec::exists(self, *k, scope)?),
            Expr::Call {
                name,
                distinct,
                star,
                args,
            } => {
                if is_aggregate(name) {
                    let Some(rows) = group else {
                        return Err(err(format!(
                            "{name}() is an aggregate and is only allowed in RETURN, WITH and \
                             ORDER BY"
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

    /// `x[i]`.
    #[inline(never)]
    fn index(&self, x: V, i: V) -> Result<V> {
        Ok(match (x, i) {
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
                .view
                .node_attrs(n)
                .and_then(|m| m.get(&*k))
                .map_or(V::Null, V::from_value),
            (V::Edge(u, w), V::Str(k)) => self
                .view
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
        })
    }

    /// `x[from..to]`.
    #[inline(never)]
    fn slice(
        &self,
        x: &Expr,
        from: &Option<Box<Expr>>,
        to: &Option<Box<Expr>>,
        scope: &Scope<'_>,
        group: Option<&[&Row]>,
    ) -> Result<V> {
        let ev = |x: &Expr| self.eval(x, scope, group);
        let list = ev(x)?;
        let bound =
            |b: &Option<Box<Expr>>| -> Result<Option<V>> { b.as_ref().map(|b| ev(b)).transpose() };
        let (from, to) = (bound(from)?, bound(to)?);
        Ok(match (list, from, to) {
            (V::Null, ..) | (_, Some(V::Null), _) | (_, _, Some(V::Null)) => V::Null,
            (V::List(items), from, to) => {
                let len = items.len() as i64;
                let at = |b: Option<V>, default: i64| -> Result<i64> {
                    match b {
                        None => Ok(default),
                        Some(V::Int(k)) => Ok(if k < 0 { len + k } else { k }.clamp(0, len)),
                        Some(other) => Err(err(format!(
                            "a list slice needs integer bounds, got a {}",
                            other.type_name()
                        ))),
                    }
                };
                let (a, b) = (at(from, 0)?, at(to, len)?);
                if a >= b {
                    V::List(Vec::new())
                } else {
                    V::List(items[a as usize..b as usize].to_vec())
                }
            }
            (other, ..) => {
                return Err(err(format!("cannot slice a {}", other.type_name())));
            }
        })
    }

    /// `CASE` (`e` is one).
    #[inline(never)]
    fn case(&self, e: &Expr, scope: &Scope<'_>, group: Option<&[&Row]>) -> Result<V> {
        let Expr::Case {
            operand,
            whens,
            default,
        } = e
        else {
            unreachable!("called for CASE")
        };
        let ev = |x: &Expr| self.eval(x, scope, group);
        let subject = operand.as_ref().map(|o| ev(o)).transpose()?;
        for (when, then) in whens {
            let w = ev(when)?;
            let hit = match &subject {
                Some(s) => equal(s, &w) == Some(true),
                None => truth(&w, "WHEN")? == Some(true),
            };
            if hit {
                return ev(then);
            }
        }
        match default {
            Some(d) => ev(d),
            None => Ok(V::Null),
        }
    }

    /// A list comprehension or a quantifier (`e` is one).
    #[inline(never)]
    fn over_list(&self, e: &Expr, scope: &Scope<'_>, group: Option<&[&Row]>) -> Result<V> {
        let (var, list, what) = match e {
            Expr::ListComp { var, list, .. } => (var, list, "a list comprehension"),
            Expr::Quantified { var, list, .. } => (var, list, "a quantifier"),
            _ => unreachable!("called for list comprehensions and quantifiers"),
        };
        let items = match self.eval(list, scope, group)? {
            V::Null => return Ok(V::Null),
            V::List(items) => items,
            other => {
                return Err(err(format!(
                    "{what} needs a list, got a {}",
                    other.type_name()
                )));
            }
        };
        let with = |item: V, f: &mut dyn FnMut(&Local<'_>, &Scope<'_>) -> Result<()>| {
            let local = Local {
                name: var,
                value: item,
                outer: scope.locals,
            };
            let inner = Scope {
                locals: Some(&local),
                ..*scope
            };
            f(&local, &inner)
        };
        if let Expr::ListComp { filter, map, .. } = e {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                with(item, &mut |local, inner| {
                    if let Some(f) = filter
                        && truth(&self.eval(f, inner, group)?, "WHERE")? != Some(true)
                    {
                        return Ok(());
                    }
                    out.push(match map {
                        Some(m) => self.eval(m, inner, group)?,
                        None => local.value.clone(),
                    });
                    Ok(())
                })?;
            }
            return Ok(V::List(out));
        }
        let Expr::Quantified { kind, pred, .. } = e else {
            unreachable!("matched above")
        };
        let (mut trues, mut falses, mut unknown) = (0usize, 0usize, false);
        for item in items {
            with(item, &mut |_, inner| {
                match truth(&self.eval(pred, inner, group)?, "WHERE")? {
                    Some(true) => trues += 1,
                    Some(false) => falses += 1,
                    None => unknown = true,
                }
                Ok(())
            })?;
        }
        Ok(bool_or_null(match kind {
            Quantifier::Any if trues > 0 => Some(true),
            Quantifier::None if trues > 0 => Some(false),
            Quantifier::All if falses > 0 => Some(false),
            Quantifier::Single if trues > 1 => Some(false),
            _ if unknown => None,
            Quantifier::Any => Some(false),
            Quantifier::None | Quantifier::All => Some(true),
            Quantifier::Single => Some(trues == 1),
        }))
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
        let g = self.view;
        Ok(match name {
            "id" => match x {
                V::Node(n) => V::Str(g.id(*n).clone()),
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
                let weight = g.weight(u, w);
                V::Int(i64::try_from(weight).map_err(|_| err("weight() above 2**63 - 1"))?)
            }
            "startnode" => V::Node(edge(x)?.0),
            "endnode" => V::Node(edge(x)?.1),
            "type" => {
                let (u, w) = edge(x)?;
                g.edge_attrs(u, w)
                    .and_then(|m| m.get("type"))
                    .map_or(V::Null, V::from_value)
            }
            "labels" => V::List(
                labels(g.node_attrs(node(x)?))
                    .into_iter()
                    .map(V::Str)
                    .collect(),
            ),
            "properties" => match x {
                V::Node(n) => attrs_map(g.node_attrs(*n)),
                V::Edge(u, w) => attrs_map(g.edge_attrs(*u, *w)),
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
                    V::Node(n) => attrs_map(g.node_attrs(*n)),
                    V::Edge(u, w) => attrs_map(g.edge_attrs(*u, *w)),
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
            "degree" => V::Int(g.degree(node(x)?) as i64),
            "out_degree" | "outdegree" => V::Int(g.out_degree(node(x)?) as i64),
            "in_degree" | "indegree" => V::Int(g.in_degree(node(x)?) as i64),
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
                V::Node(n) => V::Str(g.id(*n).clone()),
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
            let inner = Scope { row, ..*scope };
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
            "min" => values
                .into_iter()
                .min_by(|a, b| self.order(a, b))
                .unwrap_or(V::Null),
            "max" => values
                .into_iter()
                .max_by(|a, b| self.order(a, b))
                .unwrap_or(V::Null),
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
