//! Evaluation of expressions on rows (see the [module docs](super)).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::analysis::{is_aggregate, is_fixed, misplaced_aggregate};
use super::exec::{Program, Row};
use super::links::Trail;
use super::lists::{ListSet, Side};
use super::matcher::Condition;
use super::syntax::{BinOp, Expr, Nth, Quantifier};
use super::value::{
    Key, Shared, Slots, V, among, attrs_map, bool_or_null, cmp_total, cmp_with, combined, decides,
    decimal_to_int, deviation, equal, err, float_to_int, has_label, interpolate, labels, mean,
    negated, position, related, sum, truth,
};
use super::view::GraphView;
use crate::algorithms::portable;
use crate::attrs::Value;
use crate::cancel::{Ticker, poll_by};
use crate::error::Result;
use std::cmp::Ordering;

/// The rows that aggregates go through.
pub(crate) struct Members<'r> {
    pub(crate) rows: &'r [&'r Row],
    /// The values of some of the aggregate calls, which do not need the rows then. A call is known
    /// by its place in the statement: a name for it could be that of a column or a variable.
    pub(crate) known: &'r [(&'r Expr, V)],
}

impl<'r> Members<'r> {
    pub(crate) fn of(rows: &'r [&'r Row]) -> Self {
        Members { rows, known: &[] }
    }
}

/// The group of rows, where aggregates are allowed.
pub(crate) type Group<'r> = Option<&'r Members<'r>>;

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
    pub(crate) fn lookup(&self, name: &str) -> Result<Option<&'r V>> {
        let mut local = self.locals;
        while let Some(l) = local {
            if l.name == name {
                return Ok(Some(&l.value));
            }
            local = l.outer;
        }
        if let Some(v) = self.aliases.and_then(|a| a.get(name)) {
            return Ok(Some(v));
        }
        let slot = *self
            .slots
            .get(name)
            .ok_or_else(|| err(format!("unknown variable `{name}`")))?;
        Ok(self.row.get(slot).and_then(Option::as_ref))
    }

    /// The value of the bound variable `name`.
    pub(crate) fn value(&self, name: &str) -> Result<&'r V> {
        self.lookup(name)?
            .ok_or_else(|| err(format!("variable `{name}` is used before it is bound")))
    }
}

/// A chain of operators at work (an [`Expr::Chain`] or an [`Expr::Compare`]).
struct Operands<'e> {
    /// What the operands so far give; for comparisons the last of them, and at the end whether
    /// all are related.
    value: V,
    /// For comparisons, whether the neighbors so far are related.
    related: Option<bool>,
    comparison: bool,
    /// The operator before the operand that is evaluated now, unless that is the first one.
    op: Option<BinOp>,
    /// The operators and operands after it.
    rest: &'e [(BinOp, Expr)],
}

impl<'e> Operands<'e> {
    /// The start of the chain `e` and its first operand, if `e` is a chain.
    fn of(e: &'e Expr) -> Option<(Self, &'e Expr)> {
        let (first, rest) = match e {
            Expr::Chain(first, rest) | Expr::Compare(first, rest) => (first, rest),
            _ => return None,
        };
        let start = Operands {
            value: V::Null,
            related: Some(true),
            comparison: matches!(e, Expr::Compare(..)),
            op: None,
            rest,
        };
        Some((start, first))
    }

    /// Whether no operand of this chain, which begins with `first`, has parts of its own.
    fn flat(&self, first: &Expr) -> bool {
        let simple = |e: &Expr| match e {
            Expr::Prop(x, _) => matches!(**x, Expr::Var(_)),
            _ => matches!(e, Expr::Lit(_) | Expr::Null | Expr::Param(_) | Expr::Var(_)),
        };
        simple(first) && self.rest.iter().all(|(_, x)| simple(x))
    }

    /// Takes the value of the operand that was evaluated and returns the next one to evaluate,
    /// or `None` once `value` is the value of the chain. An operand is skipped if the value
    /// before it decides the result, so a condition can guard the next one (`x <> 0 AND 1 / x > y`).
    #[inline(never)]
    fn take(&mut self, operand: V) -> Result<Option<&'e Expr>> {
        let op = self.op.take();
        if self.comparison {
            match op.map_or(Some(true), |op| related(op, &self.value, &operand)) {
                Some(true) => {}
                Some(false) => {
                    self.value = V::Bool(false);
                    return Ok(None);
                }
                None => self.related = None,
            }
            self.value = operand;
        } else {
            self.value = match op {
                None => operand,
                Some(op) => {
                    let before = std::mem::replace(&mut self.value, V::Null);
                    combined(op, before, operand)?
                }
            };
        }
        while let Some(((op, next), rest)) = self.rest.split_first() {
            self.rest = rest;
            if self.comparison || !decides(*op, &self.value)? {
                self.op = Some(*op);
                return Ok(Some(next));
            }
        }
        if self.comparison {
            self.value = bool_or_null(self.related);
        }
        Ok(None)
    }
}

/// A path as a query returns it: `{"nodes": [...], "relationships": [[u, v], ...]}`, with the ID that
/// `id` gives for each node.
pub(crate) fn path_value(path: &Trail, id: impl Fn(u32) -> Arc<str>) -> Value {
    let nodes: Vec<Value> = path
        .nodes()
        .into_iter()
        .map(|n| Value::Str(id(n)))
        .collect();
    let edges = path.edges().into_iter();
    let edges: Vec<Value> = edges
        .map(|(u, w)| Value::from(vec![Value::Str(id(u)), Value::Str(id(w))]))
        .collect();
    let entries = [("nodes", nodes), ("relationships", edges)];
    let entries = entries.map(|(key, items)| (Arc::from(key), Value::from(items)));
    Value::Map(Arc::new(entries.into_iter().collect()))
}

/// `x[from..to]` on values.
#[inline(never)]
fn sliced(x: V, from: Option<V>, to: Option<V>) -> Result<V> {
    match (x, from, to) {
        (V::Null, ..) | (_, Some(V::Null), _) | (_, _, Some(V::Null)) => Ok(V::Null),
        (V::List(items), from, to) => {
            let len = items.len() as i64;
            let at = |bound: Option<V>, default: i64| -> Result<usize> {
                match bound {
                    None => Ok(default as usize),
                    Some(V::Int(k)) => Ok(if k < 0 { len + k } else { k }.clamp(0, len) as usize),
                    Some(other) => Err(err(format!(
                        "a list slice needs integer bounds, got a {}",
                        other.type_name()
                    ))),
                }
            };
            let (from, to) = (at(from, 0)?, at(to, len)?);
            Ok(V::List(items.get(from..to).unwrap_or(&[]).to_vec().into()))
        }
        (other, ..) => Err(err(format!("cannot slice a {}", other.type_name()))),
    }
}

impl<'a, G: GraphView> Cx<'a, G> {
    /// The total order of `ORDER BY`, `min` and `max` (nodes in ID order).
    pub(crate) fn order(&self, a: &V, b: &V) -> Ordering {
        cmp_with(a, b, &|x, y| self.view.node_order(x, y))
    }

    /// Whether every condition is true for `row`.
    pub(crate) fn holds(
        &self,
        conditions: &[Condition<'_>],
        row: &[Option<V>],
        slots: &Slots,
    ) -> Result<bool> {
        let scope = Scope::new(row, slots);
        for c in conditions {
            let holds = match c {
                Condition::True(e) => truth(&self.eval(e, &scope, None)?, "WHERE")?,
                Condition::Related(a, op, b) => {
                    let a = self.eval(a, &scope, None)?;
                    related(*op, &a, &self.eval(b, &scope, None)?)
                }
            };
            if holds != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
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
            V::Path(path) => path_value(path, |n| self.view.id(n).clone()),
        }
    }

    /// The value of `e` in `scope`; `group` holds the rows of the group when aggregates are
    /// allowed.
    ///
    /// This only dispatches. Every kind of expression with parts has a function of its own,
    /// which evaluates the parts and leaves the work on their values to yet another function, and
    /// none of them is inlined: so a level of nesting takes no more stack than its own kind
    /// needs, instead of what all of them together need.
    pub(crate) fn eval(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        match e {
            Expr::Lit(value) => Ok(V::from_value(value)),
            Expr::Null => Ok(V::Null),
            Expr::Var(name) => self.var(name, scope),
            Expr::Param(name) => self.param(name),
            Expr::Prop(x, key) => self.prop(x, key, scope, group),
            Expr::Index(x, i) => self.index(x, i, scope, group),
            Expr::Slice(x, from, to) => self.slice(x, from.as_deref(), to.as_deref(), scope, group),
            Expr::List(items) => self.list(items, scope, group),
            Expr::Map(items) => self.map(items, scope, group),
            Expr::Neg(x) => self.neg(x, scope, group),
            Expr::Pos(x) => match self.eval(x, scope, group)? {
                v @ (V::Int(_) | V::Float(_) | V::Null) => Ok(v),
                v => Err(err(format!(
                    "unary + needs a number, not a {}",
                    v.type_name()
                ))),
            },
            Expr::Not(x) => self.not(x, scope, group),
            Expr::Chain(..) | Expr::Compare(..) => self.operators(e, scope, group),
            Expr::IsNull(x, negated) => self.is_null(x, *negated, scope, group),
            Expr::HasLabels(x, wanted) => self.has_labels(x, wanted, scope, group),
            Expr::Call { .. } => self.call(e, scope, group),
            Expr::Case { .. } => self.case(e, scope, group),
            Expr::ListComp { .. } => self.comprehension(e, scope, group),
            Expr::Quantified { .. } => self.quantified(e, scope, group),
            Expr::Exists(k, _) => self.exists(k.0, scope),
            Expr::Count(k, _) => self.count(k.0, scope),
            Expr::Collect(k, _) => self.collect(k.0, scope),
        }
    }

    #[inline(never)]
    fn var(&self, name: &str, scope: &Scope<'_>) -> Result<V> {
        // (The copy takes no time, but what reads a long list goes through it.)
        let value = scope.value(name)?;
        poll_by(value.polls());
        Ok(value.clone())
    }

    #[inline(never)]
    fn param(&self, name: &str) -> Result<V> {
        let Some(value) = self.params.get(name) else {
            return Err(err(format!("missing parameter ${name}")));
        };
        let Some(kept) = self.program.and_then(|p| p.lists.param(name)) else {
            return Ok(V::from_value(value));
        };
        if let Some(value) = kept.get() {
            poll_by(value.polls());
            return Ok(value.clone());
        }
        let value = V::from_value(value);
        Ok(kept.get_or_init(|| value).clone())
    }

    /// The value of `x`: a variable where it is, without a copy, anything else in `kept`.
    fn read<'v>(
        &self,
        x: &Expr,
        scope: &Scope<'v>,
        group: Group<'_>,
        kept: &'v mut V,
    ) -> Result<&'v V> {
        if let Expr::Var(name) = x {
            return scope.value(name);
        }
        *kept = self.eval(x, scope, group)?;
        Ok(kept)
    }

    /// `x.key`.
    #[inline(never)]
    fn prop(&self, x: &Expr, key: &str, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let mut kept = V::Null;
        self.property(self.read(x, scope, group, &mut kept)?, key)
    }

    #[inline(never)]
    fn property(&self, x: &V, key: &str) -> Result<V> {
        let attrs = match x {
            V::Node(n) => self.view.node_attrs(*n),
            V::Edge(u, w) => self.view.edge_attrs(*u, *w),
            V::Null => None,
            V::Map(map) => return Ok(map.get(key).cloned().unwrap_or(V::Null)),
            other => {
                return Err(err(format!(
                    "cannot read property `{key}` of a {}",
                    other.type_name()
                )));
            }
        };
        Ok(attrs
            .and_then(|m| m.get(key))
            .map_or(V::Null, V::from_value))
    }

    /// `x[i]`.
    #[inline(never)]
    fn index(&self, x: &Expr, i: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let mut kept = V::Null;
        let x = self.read(x, scope, group, &mut kept)?;
        let i = self.eval(i, scope, group)?;
        self.element(x, &i)
    }

    #[inline(never)]
    fn element(&self, x: &V, i: &V) -> Result<V> {
        match (x, i) {
            (V::Null, _) | (_, V::Null) => Ok(V::Null),
            (V::List(items), V::Int(k)) => {
                let len = items.len() as i64;
                let k = if *k < 0 { len + k } else { *k };
                Ok(if (0..len).contains(&k) {
                    items[k as usize].clone()
                } else {
                    V::Null
                })
            }
            (V::Map(_) | V::Node(_) | V::Edge(..), V::Str(key)) => self.property(x, key),
            (x, i) => Err(err(format!(
                "cannot index a {} with a {}",
                x.type_name(),
                i.type_name()
            ))),
        }
    }

    /// `x[from..to]`.
    #[inline(never)]
    fn slice(
        &self,
        x: &Expr,
        from: Option<&Expr>,
        to: Option<&Expr>,
        scope: &Scope<'_>,
        group: Group<'_>,
    ) -> Result<V> {
        let x = self.eval(x, scope, group)?;
        let from = match from {
            Some(e) => Some(self.eval(e, scope, group)?),
            None => None,
        };
        let to = match to {
            Some(e) => Some(self.eval(e, scope, group)?),
            None => None,
        };
        sliced(x, from, to)
    }

    #[inline(never)]
    fn list(&self, items: &[Expr], scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let mut out = Vec::with_capacity(items.len());
        for x in items {
            out.push(self.eval(x, scope, group)?.inner()?);
        }
        Ok(V::List(out.into()))
    }

    #[inline(never)]
    fn map(&self, items: &[(String, Expr)], scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let mut out = BTreeMap::new();
        for (key, x) in items {
            let value = self.eval(x, scope, group)?.inner()?;
            out.insert(Arc::from(key.as_str()), value);
        }
        Ok(V::Map(out.into()))
    }

    #[inline(never)]
    fn neg(&self, x: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        negated(&self.eval(x, scope, group)?)
    }

    #[inline(never)]
    fn not(&self, x: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let x = self.eval(x, scope, group)?;
        Ok(bool_or_null(truth(&x, "NOT")?.map(|b| !b)))
    }

    /// The value of a chain of operators (`e` is one), from left to right.
    ///
    /// An operand is often another chain, of operators that bind tighter. The chains around it
    /// wait in `outer` instead of on the stack, so that a level of nesting takes the same stack
    /// whatever operators it has.
    #[inline(never)]
    fn operators(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let mut outer: Vec<Operands<'_>> = Vec::new();
        let (mut chain, mut operand) = Operands::of(e).expect("called for chains");
        loop {
            // (A chain that nests no deeper is cheaper to evaluate by a call.)
            if let Some((inner, first)) = Operands::of(operand)
                && !inner.flat(first)
            {
                outer.push(std::mem::replace(&mut chain, inner));
                operand = first;
                continue;
            }
            let mut value = self.eval(operand, scope, group)?;
            loop {
                if let Some(next) = chain.take(value)? {
                    if let Some(BinOp::In(n)) = chain.op
                        && let Some(found) = self.found_in(&chain.value, n, next, scope)?
                    {
                        // (The chain goes on after its next operand.)
                        chain.op = None;
                        value = found;
                        continue;
                    }
                    operand = next;
                    break;
                }
                value = std::mem::replace(&mut chain.value, V::Null);
                match outer.pop() {
                    Some(around) => chain = around,
                    None => return Ok(value),
                }
            }
        }
    }

    /// The right side `list` of the `IN` number `n`, evaluated only once if it is the same for every
    /// row.
    #[inline(never)]
    pub(crate) fn side(&self, n: Nth, list: &Expr) -> Result<&'a Side> {
        let Some(side) = self.program.and_then(|p| p.lists.side(n)) else {
            return Ok(&Side::Varies);
        };
        #[cfg(test)]
        if super::lists::probes::WALK.get() {
            return Ok(&Side::Varies);
        }
        if let Some(known) = side.get() {
            return Ok(known);
        }
        let found = if is_fixed(list) {
            match self.eval(list, &Scope::new(&[], &Slots::default()), None)? {
                V::List(items) => Side::Set(ListSet::new(&items)),
                other => Side::Value(other),
            }
        } else {
            Side::Varies
        };
        Ok(side.get_or_init(|| found))
    }

    /// `x IN list` (the `IN` number `n`), or `None` if `list` has to be evaluated for it.
    #[inline(never)]
    fn found_in(&self, x: &V, n: Nth, list: &Expr, scope: &Scope<'_>) -> Result<Option<V>> {
        Ok(Some(match self.side(n, list)? {
            Side::Set(set) => bool_or_null(set.contains(x)),
            Side::Value(value) => among(x, value)?,
            Side::Varies => match (list, self.program) {
                (Expr::Var(name), Some(program)) => match scope.value(name)? {
                    V::List(items) => bool_or_null(program.recent.contains(n, x, items)),
                    other => among(x, other)?,
                },
                _ => return Ok(None),
            },
        }))
    }

    #[inline(never)]
    fn is_null(&self, x: &Expr, negated: bool, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let x = self.eval(x, scope, group)?;
        Ok(V::Bool(matches!(x, V::Null) != negated))
    }

    #[inline(never)]
    fn has_labels(
        &self,
        x: &Expr,
        wanted: &[String],
        scope: &Scope<'_>,
        group: Group<'_>,
    ) -> Result<V> {
        match self.eval(x, scope, group)? {
            V::Null => Ok(V::Null),
            V::Node(n) => {
                let attrs = self.view.node_attrs(n);
                Ok(V::Bool(wanted.iter().all(|l| has_label(attrs, l))))
            }
            V::Edge(u, v) => {
                let attrs = self.view.edge_attrs(u, v);
                let ty = attrs.and_then(|m| m.get("type"));
                let is = |l: &String| matches!(ty, Some(Value::Str(t)) if **t == **l);
                Ok(V::Bool(wanted.iter().all(is)))
            }
            other => Err(err(format!(
                "a label or type test needs a node or a relationship, got a {}",
                other.type_name()
            ))),
        }
    }

    /// A call (`e` is one).
    #[inline(never)]
    fn call(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let Expr::Call {
            name,
            distinct,
            star,
            args,
        } = e
        else {
            unreachable!("called for calls")
        };
        if is_aggregate(name) {
            return self.aggregate(e, scope, group);
        }
        if *star || *distinct {
            return Err(err(format!("{name}() does not take * or DISTINCT")));
        }
        let mut values = Vec::with_capacity(args.len());
        for x in args {
            values.push(self.eval(x, scope, group)?);
        }
        self.function(name, values)
    }

    /// `CASE` (`e` is one).
    #[inline(never)]
    fn case(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let Expr::Case {
            operand,
            whens,
            default,
        } = e
        else {
            unreachable!("called for CASE")
        };
        let subject = match operand {
            Some(x) => Some(self.eval(x, scope, group)?),
            None => None,
        };
        for (when, then) in whens {
            let when = self.eval(when, scope, group)?;
            let hit = match &subject {
                Some(x) => equal(x, &when),
                None => truth(&when, "WHEN")?,
            };
            if hit == Some(true) {
                return self.eval(then, scope, group);
            }
        }
        match default {
            Some(x) => self.eval(x, scope, group),
            None => Ok(V::Null),
        }
    }

    /// The elements of the list `x` that a comprehension or quantifier goes through, `None` for
    /// null.
    fn elements(
        &self,
        x: &Expr,
        what: &str,
        scope: &Scope<'_>,
        group: Group<'_>,
    ) -> Result<Option<Shared<Vec<V>>>> {
        match self.eval(x, scope, group)? {
            V::Null => Ok(None),
            V::List(items) => Ok(Some(items)),
            other => Err(err(format!(
                "{what} needs a list, got a {}",
                other.type_name()
            ))),
        }
    }

    /// A list comprehension (`e` is one).
    #[inline(never)]
    fn comprehension(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let ticker = Ticker::new();
        let Expr::ListComp {
            var,
            list,
            filter,
            map,
        } = e
        else {
            unreachable!("called for list comprehensions")
        };
        let Some(items) = self.elements(list, "a list comprehension", scope, group)? else {
            return Ok(V::Null);
        };
        let mut out = Vec::with_capacity(items.len());
        for item in &items {
            ticker.tick();
            let local = Local {
                name: var,
                value: item.clone(),
                outer: scope.locals,
            };
            let inner = Scope {
                locals: Some(&local),
                ..*scope
            };
            if let Some(f) = filter
                && truth(&self.eval(f, &inner, group)?, "WHERE")? != Some(true)
            {
                continue;
            }
            out.push(match map {
                Some(x) => self.eval(x, &inner, group)?.inner()?,
                None => local.value,
            });
        }
        Ok(V::List(out.into()))
    }

    /// A quantifier (`e` is one).
    #[inline(never)]
    fn quantified(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let ticker = Ticker::new();
        let Expr::Quantified {
            kind,
            var,
            list,
            pred,
        } = e
        else {
            unreachable!("called for quantifiers")
        };
        let Some(items) = self.elements(list, "a quantifier", scope, group)? else {
            return Ok(V::Null);
        };
        let (mut trues, mut falses, mut unknown) = (0usize, 0usize, false);
        for item in &items {
            ticker.tick();
            let local = Local {
                name: var,
                value: item.clone(),
                outer: scope.locals,
            };
            let inner = Scope {
                locals: Some(&local),
                ..*scope
            };
            match truth(&self.eval(pred, &inner, group)?, "WHERE")? {
                Some(true) => trues += 1,
                Some(false) => falses += 1,
                None => unknown = true,
            }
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

    #[inline(never)]
    fn exists(&self, k: usize, scope: &Scope<'_>) -> Result<V> {
        super::exec::once(self, k, || super::exec::exists(self, k, scope).map(V::Bool))
    }

    #[inline(never)]
    fn count(&self, k: usize, scope: &Scope<'_>) -> Result<V> {
        super::exec::once(self, k, || super::exec::count(self, k, scope).map(V::Int))
    }

    #[inline(never)]
    fn collect(&self, k: usize, scope: &Scope<'_>) -> Result<V> {
        super::exec::once(self, k, || super::exec::collect(self, k, scope))
    }

    #[inline(never)]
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
                return Ok(V::List(Vec::new().into()));
            }
            let count = gap / stride + 1;
            if count > 10_000_000 {
                return Err(err("range() would produce more than 10,000,000 values"));
            }
            let ticker = Ticker::new();
            let value = |k| {
                ticker.tick();
                V::Int((start as i128 + k * step as i128) as i64)
            };
            return Ok(V::List((0..count).map(value).collect()));
        }
        if let "pi" | "e" = name {
            arity(0)?;
            return Ok(V::Float(match name {
                "pi" => std::f64::consts::PI,
                _ => std::f64::consts::E,
            }));
        }
        if let "substring" | "left" | "right" | "replace" | "split" | "atan2" = name {
            return several(name, &args);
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
            "nodes" | "relationships" => match x {
                V::Path(path) if name == "nodes" => {
                    V::List(path.nodes().into_iter().map(V::Node).collect())
                }
                V::Path(path) => V::List(
                    path.edges()
                        .into_iter()
                        .map(|(a, b)| V::Edge(a, b))
                        .collect(),
                ),
                other => {
                    return Err(err(format!(
                        "{name}() needs a path, got a {}",
                        other.type_name()
                    )));
                }
            },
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
                V::List(map.keys().cloned().map(V::Str).collect())
            }
            "degree" => V::Int(g.degree(node(x)?) as i64),
            "out_degree" | "outdegree" => V::Int(g.out_degree(node(x)?) as i64),
            "in_degree" | "indegree" => V::Int(g.in_degree(node(x)?) as i64),
            "size" | "length" => match x {
                V::List(items) => V::Int(items.len() as i64),
                V::Str(s) => V::Int(s.chars().count() as i64),
                V::Map(m) => V::Int(m.len() as i64),
                V::Path(path) if name == "length" => V::Int(i64::from(path.links.len())),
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
            "ceil" | "floor" | "round" | "sqrt" | "exp" | "log" | "log10" | "sin" | "cos"
            | "tan" | "cot" | "asin" | "acos" | "atan" | "degrees" | "radians" | "haversin" => {
                let f = x.number().ok_or_else(|| {
                    err(format!("{name}() needs a number, got a {}", x.type_name()))
                })?;
                V::Float(match name {
                    "ceil" => f.ceil(),
                    "floor" => f.floor(),
                    "round" => portable::round(f),
                    "sqrt" => f.sqrt(),
                    "exp" => portable::exp(f),
                    "log" => portable::ln(f),
                    "log10" => portable::log10(f),
                    "sin" => portable::sin_cos(f).0,
                    "cos" => portable::sin_cos(f).1,
                    "tan" => portable::tan(f),
                    "cot" => portable::cot(f),
                    "asin" => portable::asin(f),
                    "acos" => portable::acos(f),
                    "atan" => portable::atan2(f, 1.0),
                    "degrees" => f * (180.0 / std::f64::consts::PI),
                    "radians" => f * (std::f64::consts::PI / 180.0),
                    _ => {
                        let sin = portable::sin_cos(f / 2.0).0;
                        sin * sin
                    }
                })
            }
            "tointeger" => match x {
                V::Int(_) => x.clone(),
                V::Float(f) => float_to_int(*f).map_or(V::Null, V::Int),
                V::Str(s) => decimal_to_int(s.trim()).map_or(V::Null, V::Int),
                V::Bool(b) => V::Int(i64::from(*b)),
                _ => V::Null,
            },
            "tofloat" => match x {
                V::Int(i) => V::Float(*i as f64),
                V::Float(_) => x.clone(),
                V::Str(s) => s.trim().parse::<f64>().map_or(V::Null, V::Float),
                _ => V::Null,
            },
            "toboolean" => match x {
                V::Bool(_) => x.clone(),
                V::Int(i) => V::Bool(*i != 0),
                V::Str(s) => match s.trim() {
                    s if s.eq_ignore_ascii_case("true") => V::Bool(true),
                    s if s.eq_ignore_ascii_case("false") => V::Bool(false),
                    _ => V::Null,
                },
                other => {
                    return Err(err(format!(
                        "toBoolean() cannot convert a {}",
                        other.type_name()
                    )));
                }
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
            "tolower" | "toupper" | "trim" | "ltrim" | "rtrim" => match x {
                V::Str(s) => V::Str(
                    match name {
                        "tolower" => s.to_lowercase(),
                        "toupper" => s.to_uppercase(),
                        "ltrim" => s.trim_start().to_owned(),
                        "rtrim" => s.trim_end().to_owned(),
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

    /// An aggregate (`e` is a call of one) over the rows of `group`.
    #[inline(never)]
    fn aggregate(&self, e: &Expr, scope: &Scope<'_>, group: Group<'_>) -> Result<V> {
        let Expr::Call {
            name,
            distinct,
            star,
            args,
        } = e
        else {
            unreachable!("called for calls")
        };
        let ticker = Ticker::new();
        let Some(Members { rows, known }) = group else {
            return Err(misplaced_aggregate(name));
        };
        if let Some((_, value)) = known.iter().find(|(call, _)| std::ptr::eq(*call, e)) {
            return Ok(value.clone());
        }
        if *star {
            if name != "count" || !args.is_empty() {
                return Err(err("only count(*) takes *"));
            }
            return Ok(V::Int(rows.len() as i64));
        }
        let takes = 1 + usize::from(name.starts_with("percentile"));
        if args.len() != takes {
            return Err(err(format!(
                "{name}() takes {takes} argument(s), got {}",
                args.len()
            )));
        }
        let mut place = None;
        let mut values = Vec::with_capacity(rows.len());
        for row in *rows {
            ticker.tick();
            // The rows before the projection, without its columns: one of the same name does not
            // hide a variable here, as it does in the rest of an ORDER BY.
            let inner = Scope {
                row,
                aliases: None,
                ..*scope
            };
            let v = self.eval(&args[0], &inner, None)?;
            if !matches!(v, V::Null) {
                values.push(v);
            }
            if let Some(p) = args.get(1) {
                let p = self.eval(p, &inner, None)?;
                if cmp_total(place.get_or_insert_with(|| p.clone()), &p).is_ne() {
                    return Err(err(format!(
                        "{name}() needs the same percentile for every row of a group"
                    )));
                }
            }
        }
        self.aggregated(name, *distinct, values, place)
    }

    /// The aggregate `name` of `values`, none of which is null; `place` is the second argument of
    /// a percentile over at least one row.
    #[inline(never)]
    fn aggregated(
        &self,
        name: &str,
        distinct: bool,
        mut values: Vec<V>,
        place: Option<V>,
    ) -> Result<V> {
        let ticker = Ticker::new();
        if distinct {
            let mut seen = BTreeSet::new();
            values.retain(|v| {
                ticker.tick();
                seen.insert(Key(vec![v.clone()]))
            });
        }
        Ok(match name {
            "count" => V::Int(values.len() as i64),
            "collect" => V::List(values.into_iter().map(V::inner).collect::<Result<_>>()?),
            "min" => values
                .into_iter()
                .min_by(|a, b| self.order(a, b))
                .unwrap_or(V::Null),
            "max" => values
                .into_iter()
                .max_by(|a, b| self.order(a, b))
                .unwrap_or(V::Null),
            _ => {
                let number = |v: &V| matches!(v, V::Int(_) | V::Float(_));
                if let Some(other) = values.iter().find(|v| !number(v)) {
                    return Err(err(format!(
                        "{name}() needs numbers, got a {}",
                        other.type_name()
                    )));
                }
                match name {
                    "sum" => sum(&values)?,
                    "avg" => mean(&values).map_or(V::Null, V::Float),
                    "stdev" => V::Float(deviation(&values, 1)),
                    "stdevp" => V::Float(deviation(&values, 0)),
                    "percentiledisc" | "percentilecont" => percentile(name, values, place)?,
                    _ => unreachable!("aggregate names are checked"),
                }
            }
        })
    }
}

/// The functions of texts and numbers with several arguments; null if one of them is null.
#[inline(never)]
fn several(name: &str, args: &[V]) -> Result<V> {
    if args.iter().any(|x| matches!(x, V::Null)) {
        return Ok(V::Null);
    }
    let text = |x: &V| match x {
        V::Str(s) => Ok(s.clone()),
        other => Err(err(format!(
            "{name}() needs a string, got a {}",
            other.type_name()
        ))),
    };
    // A number of characters. One that does not fit is more than any text has.
    let count = |x: &V| match x {
        V::Int(n) if *n < 0 => Err(err(format!("{name}() needs a number from 0, got {n}"))),
        V::Int(n) => Ok(usize::try_from(*n).unwrap_or(usize::MAX)),
        other => Err(err(format!(
            "{name}() needs an integer, got a {}",
            other.type_name()
        ))),
    };
    let number = |x: &V| {
        x.number()
            .ok_or_else(|| err(format!("{name}() needs a number, got a {}", x.type_name())))
    };
    // The byte where character `n` starts, or the end.
    let byte = |s: &str, n: usize| s.char_indices().nth(n).map_or(s.len(), |(i, _)| i);
    Ok(match (name, args) {
        ("atan2", [y, x]) => V::Float(portable::atan2(number(y)?, number(x)?)),
        ("left", [s, n]) => {
            let (s, n) = (text(s)?, count(n)?);
            V::Str(s[..byte(&s, n)].into())
        }
        ("right", [s, n]) => {
            let (s, n) = (text(s)?, count(n)?);
            let skipped = s.chars().count().saturating_sub(n);
            V::Str(s[byte(&s, skipped)..].into())
        }
        ("substring", [s, start, length @ ..]) if length.len() < 2 => {
            let (s, start) = (text(s)?, count(start)?);
            let rest = &s[byte(&s, start)..];
            let end = match length {
                [n] => byte(rest, count(n)?),
                _ => rest.len(),
            };
            V::Str(rest[..end].into())
        }
        ("replace", [s, old, new]) => V::Str(text(s)?.replace(&*text(old)?, &text(new)?).into()),
        ("split", [s, by]) => {
            let (s, by) = (text(s)?, text(by)?);
            let part = |part: &str| V::Str(part.into());
            V::List(if by.is_empty() && !s.is_empty() {
                s.chars().map(|c| V::Str(c.to_string().into())).collect()
            } else if by.is_empty() {
                vec![part("")].into()
            } else {
                s.split(&*by).map(part).collect()
            })
        }
        _ => {
            return Err(err(format!(
                "{name}() does not take {} argument(s)",
                args.len()
            )));
        }
    })
}

/// The percentile `place` of numbers: for `percentileDisc` the first that at least this part of
/// them does not exceed, for `percentileCont` interpolated between the two that are next to it.
fn percentile(name: &str, mut values: Vec<V>, place: Option<V>) -> Result<V> {
    let place = match place {
        None | Some(V::Null) => return Ok(V::Null),
        Some(p) => p.number().ok_or_else(|| {
            err(format!(
                "{name}() needs a percentile between 0 and 1, got a {}",
                p.type_name()
            ))
        })?,
    };
    if !(0.0..=1.0).contains(&place) {
        return Err(err(format!(
            "{name}() needs a percentile between 0 and 1, got {place:?}"
        )));
    }
    if values.is_empty() {
        return Ok(V::Null);
    }
    values.sort_by(cmp_total);
    if name == "percentiledisc" {
        let (rank, part) = position(place, values.len())?;
        return Ok(values.swap_remove(rank.saturating_sub(usize::from(part.is_zero()))));
    }
    let (below, part) = position(place, values.len() - 1)?;
    let low = &values[below];
    Ok(V::Float(if part.is_zero() {
        low.number().unwrap_or(f64::NAN)
    } else {
        interpolate(low, &values[below + 1], part)
    }))
}
