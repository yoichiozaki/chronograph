//! Static analysis of expressions: aggregates, free variables, parameters and calls, checked
//! before any row is evaluated.

use std::collections::{BTreeMap, BTreeSet};

use super::syntax::{BinOp, Clause, ClauseKind, Expr, NodePat, Pattern, RemoveItem, SetItem};
use super::value::{V, err};
use crate::attrs::Value;
use crate::error::{Error, Result};

pub(crate) const AGGREGATES: [&str; 10] = [
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "collect",
    "stdev",
    "stdevp",
    "percentiledisc",
    "percentilecont",
];

/// Scalar functions (names in lowercase).
pub(crate) const FUNCTIONS: [&str; 59] = [
    "coalesce",
    "range",
    "id",
    "weight",
    "nodes",
    "relationships",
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
    "toboolean",
    "ltrim",
    "rtrim",
    "substring",
    "left",
    "right",
    "replace",
    "split",
    "log10",
    "sin",
    "cos",
    "tan",
    "cot",
    "asin",
    "acos",
    "atan",
    "atan2",
    "degrees",
    "radians",
    "haversin",
    "pi",
    "e",
];

/// Those of [`FUNCTIONS`] that count the relationships of a node.
pub(crate) const DEGREES: [&str; 5] =
    ["degree", "out_degree", "outdegree", "in_degree", "indegree"];

pub(crate) fn is_aggregate(name: &str) -> bool {
    AGGREGATES.contains(&name)
}

/// The direct subexpressions of `e` (not those of subqueries).
pub(crate) fn children(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Lit(_)
        | Expr::Null
        | Expr::Param(_)
        | Expr::Var(_)
        | Expr::Exists(..)
        | Expr::Count(..)
        | Expr::Collect(..) => Vec::new(),
        Expr::Prop(x, _)
        | Expr::Neg(x)
        | Expr::Pos(x)
        | Expr::Not(x)
        | Expr::IsNull(x, _)
        | Expr::HasLabels(x, _) => vec![x],
        Expr::Index(a, b) => vec![a, b],
        Expr::Chain(first, rest) | Expr::Compare(first, rest) => std::iter::once(&**first)
            .chain(rest.iter().map(|(_, x)| x))
            .collect(),
        Expr::Slice(x, a, b) => std::iter::once(&**x)
            .chain(a.as_deref())
            .chain(b.as_deref())
            .collect(),
        Expr::List(items) => items.iter().collect(),
        Expr::Map(items) => items.iter().map(|(_, x)| x).collect(),
        Expr::Call { args, .. } => args.iter().collect(),
        Expr::Case {
            operand,
            whens,
            default,
        } => operand
            .as_deref()
            .into_iter()
            .chain(whens.iter().flat_map(|(w, t)| [w, t]))
            .chain(default.as_deref())
            .collect(),
        Expr::ListComp { .. } | Expr::Quantified { .. } => {
            parts(e).into_iter().map(|(_, x)| x).collect()
        }
    }
}

/// Whether a subquery is in `e`.
pub(crate) fn has_subquery(e: &Expr) -> bool {
    matches!(e, Expr::Exists(..) | Expr::Count(..) | Expr::Collect(..))
        || children(e).into_iter().any(has_subquery)
}

/// The direct subexpressions of `e`, each with the variable that `e` binds in it: the condition
/// and the result of a comprehension or quantifier see its variable, its list does not.
pub(crate) fn parts(e: &Expr) -> Vec<(Option<&str>, &Expr)> {
    match e {
        Expr::ListComp {
            var,
            list,
            filter,
            map,
        } => std::iter::once((None, &**list))
            .chain(filter.as_deref().map(|x| (Some(var.as_str()), x)))
            .chain(map.as_deref().map(|x| (Some(var.as_str()), x)))
            .collect(),
        Expr::Quantified {
            var, list, pred, ..
        } => vec![(None, list), (Some(var), pred)],
        other => children(other).into_iter().map(|x| (None, x)).collect(),
    }
}

fn with_local<'e, T>(
    bound: &mut Vec<&'e str>,
    var: Option<&'e str>,
    visit: impl FnOnce(&mut Vec<&'e str>) -> T,
) -> T {
    let outer = bound.len();
    bound.extend(var);
    let result = visit(bound);
    bound.truncate(outer);
    result
}

fn reads<'e>(e: &'e Expr, imports: &'e [Vec<String>]) -> &'e [String] {
    match e {
        Expr::Var(v) => std::slice::from_ref(v),
        Expr::Exists(k, _) | Expr::Count(k, _) | Expr::Collect(k, _) => {
            imports.get(k.0).map_or(&[], Vec::as_slice)
        }
        _ => &[],
    }
}

/// The first aggregate function that `e` calls.
fn aggregate_in(e: &Expr) -> Option<&str> {
    match e {
        Expr::Call { name, .. } if is_aggregate(name) => Some(name),
        other => children(other).into_iter().find_map(aggregate_in),
    }
}

pub(crate) fn has_aggregate(e: &Expr) -> bool {
    aggregate_in(e).is_some()
}

/// The error for the aggregate `name` where there are no groups to aggregate.
pub(crate) fn misplaced_aggregate(name: &str) -> Error {
    err(format!(
        "{name}() is an aggregate and is only allowed in RETURN, WITH and ORDER BY"
    ))
}

/// Refuses aggregates in `e`, which is not part of a projection.
pub(crate) fn no_aggregates(e: &Expr) -> Result<()> {
    match aggregate_in(e) {
        None => Ok(()),
        Some(name) => Err(misplaced_aggregate(name)),
    }
}

/// The first thing in `e` that depends on how the nodes of the graph are connected, or on which
/// there are: a degree function, `EXISTS` for a subquery or pattern, `COUNT { ... }` or a pattern comprehension. All
/// else that an expression can read is in the row or belongs to an element in it.
pub(crate) fn connections_in(e: &Expr) -> Option<&str> {
    match e {
        Expr::Exists(..) => Some("EXISTS"),
        Expr::Count(..) => Some("COUNT { ... }"),
        Expr::Collect(..) => Some("a pattern comprehension"),
        Expr::Call { name, .. } if DEGREES.contains(&name.as_str()) => Some(name),
        other => children(other).into_iter().find_map(connections_in),
    }
}

/// Whether `e` has one value for every row and every graph: it reads no variable but those that it
/// binds itself, no graph and no group of rows.
pub(crate) fn is_fixed(e: &Expr) -> bool {
    fn walk<'e>(e: &'e Expr, bound: &mut Vec<&'e str>) -> bool {
        match e {
            Expr::Var(v) => bound.contains(&v.as_str()),
            Expr::Exists(..) | Expr::Count(..) | Expr::Collect(..) => false,
            Expr::Call { name, .. } if is_aggregate(name) => false,
            _ => parts(e)
                .into_iter()
                .all(|(var, x)| with_local(bound, var, |b| walk(x, b))),
        }
    }
    walk(e, &mut Vec::new())
}

/// Calls `read` for every variable that `e` reads and does not bind itself, in order of
/// appearance. `imports[k]` lists the outer variables subquery `k` reads.
pub(crate) fn free_vars<'e>(
    e: &'e Expr,
    imports: &'e [Vec<String>],
    read: &mut dyn FnMut(&'e str),
) {
    fn walk<'e>(
        e: &'e Expr,
        imports: &'e [Vec<String>],
        bound: &mut Vec<&'e str>,
        read: &mut dyn FnMut(&'e str),
    ) {
        for v in reads(e, imports)
            .iter()
            .filter(|v| !bound.contains(&v.as_str()))
        {
            read(v);
        }
        for (var, x) in parts(e) {
            with_local(bound, var, |b| walk(x, imports, b, read));
        }
    }
    walk(e, imports, &mut Vec::new(), read);
}

/// The names that `clauses` mention, their subqueries included, and that no comprehension in
/// them binds: the variables from outside that they read are among them.
pub(crate) fn mentioned<'q>(clauses: impl IntoIterator<Item = &'q Clause>) -> BTreeSet<&'q str> {
    mentioned_in(clauses, true)
}

pub(crate) fn mentioned_in<'q>(
    clauses: impl IntoIterator<Item = &'q Clause>,
    subqueries: bool,
) -> BTreeSet<&'q str> {
    let mut found = Mentioned {
        subqueries,
        bound: Vec::new(),
        names: BTreeSet::new(),
    };
    clauses.into_iter().for_each(|c| found.clause(c));
    found.names
}

struct Mentioned<'q> {
    subqueries: bool,
    /// The variables of the comprehensions around the expression.
    bound: Vec<&'q str>,
    names: BTreeSet<&'q str>,
}

impl<'q> Mentioned<'q> {
    fn name(&mut self, v: &'q str) {
        if !self.bound.contains(&v) {
            self.names.insert(v);
        }
    }

    fn expr(&mut self, e: &'q Expr) {
        match e {
            Expr::Var(v) => self.name(v),
            Expr::Exists(_, query) | Expr::Count(_, query) | Expr::Collect(_, query)
                if self.subqueries =>
            {
                query.clauses().for_each(|c| self.clause(c));
            }
            _ => {
                for (var, x) in parts(e) {
                    self.bound.extend(var);
                    self.expr(x);
                    self.bound
                        .truncate(self.bound.len() - usize::from(var.is_some()));
                }
            }
        }
    }

    fn pattern(&mut self, p: &'q Pattern) {
        p.path.iter().for_each(|v| self.name(v));
        let node = |found: &mut Self, n: &'q NodePat| {
            n.var.iter().for_each(|v| found.name(v));
            n.props.iter().for_each(|(_, e)| found.expr(e));
        };
        node(self, &p.start);
        for (r, n) in &p.steps {
            r.var.iter().for_each(|v| self.name(v));
            r.props.iter().for_each(|(_, e)| self.expr(e));
            node(self, n);
        }
    }

    fn clause(&mut self, c: &'q Clause) {
        match &c.kind {
            ClauseKind::Match {
                patterns, filter, ..
            } => {
                patterns.iter().for_each(|p| self.pattern(p));
                filter.iter().for_each(|e| self.expr(e));
            }
            ClauseKind::Unwind { expr, var } => {
                self.expr(expr);
                self.name(var);
            }
            ClauseKind::With(p) | ClauseKind::Return(p) => {
                p.items.iter().for_each(|(e, _)| self.expr(e));
                p.order.iter().for_each(|(e, _)| self.expr(e));
                let rest = p.skip.iter().chain(&p.limit).chain(&p.filter);
                rest.for_each(|e| self.expr(e));
            }
            ClauseKind::Create(patterns) => patterns.iter().for_each(|p| self.pattern(p)),
            ClauseKind::Merge {
                pattern,
                on_create,
                on_match,
            } => {
                self.pattern(pattern);
                on_create.iter().chain(on_match).for_each(|i| self.set(i));
            }
            ClauseKind::Set(items) => items.iter().for_each(|i| self.set(i)),
            ClauseKind::Remove(items) => items.iter().for_each(|item| match item {
                RemoveItem::Property { target, .. } => self.expr(target),
                RemoveItem::Labels { var, .. } => self.name(var),
            }),
            ClauseKind::Delete { targets, .. } => targets.iter().for_each(|e| self.expr(e)),
            ClauseKind::Foreach { var, list, body } => {
                self.expr(list);
                self.name(var);
                body.iter().for_each(|c| self.clause(c));
            }
        }
    }

    fn set(&mut self, item: &'q SetItem) {
        match item {
            SetItem::Property { target, value, .. } => {
                self.expr(target);
                self.expr(value);
            }
            SetItem::Replace { var, value } | SetItem::Merge { var, value } => {
                self.name(var);
                self.expr(value);
            }
            SetItem::Labels { var, .. } => self.name(var),
        }
    }
}

/// The first parameter `e` mentions that `params` lacks (subqueries are checked when they are
/// planned).
pub(crate) fn missing_param<'e>(e: &'e Expr, params: &BTreeMap<String, Value>) -> Option<&'e str> {
    match e {
        Expr::Param(name) => (!params.contains_key(name)).then_some(name.as_str()),
        other => children(other)
            .into_iter()
            .find_map(|x| missing_param(x, params)),
    }
}

/// The name of the logical operator of `e`, if that is one.
fn logical(e: &Expr) -> Option<&'static str> {
    match e {
        Expr::Not(_) => Some("NOT"),
        Expr::Chain(_, rest) => match rest.first()?.0 {
            BinOp::And => Some("AND"),
            BinOp::Or => Some("OR"),
            BinOp::Xor => Some("XOR"),
            _ => None,
        },
        _ => None,
    }
}

/// The type of `e`, if that is a number, a string, a list or a map as it stands there.
fn literal_kind(e: &Expr) -> Option<&'static str> {
    match e {
        Expr::Pos(x) | Expr::Neg(x) => match &**x {
            Expr::Lit(Value::Int(_) | Value::Float(_)) | Expr::Pos(_) | Expr::Neg(_) => {
                literal_kind(x)
            }
            _ => None,
        },
        Expr::Lit(Value::Bool(_)) => None,
        Expr::Lit(value) => Some(V::from_value(value).type_name()),
        Expr::List(_) => Some("list"),
        Expr::Map(_) => Some("map"),
        _ => None,
    }
}

/// `Error` for a call of an unknown function anywhere in `e`, a call with the wrong number of
/// arguments or a `*` or `DISTINCT` the function does not take, an aggregate inside another
/// one or repeated by a comprehension, and an operand that no logical operator takes: checked before
/// any row is evaluated.
pub(crate) fn check_functions(e: &Expr) -> Result<()> {
    if let Expr::Call {
        name,
        distinct,
        star,
        args,
    } = e
    {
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
        let (expected, allowed) = match name.as_str() {
            _ if *star => ("no argument", 0..=0),
            "pi" | "e" => ("no argument", 0..=0),
            "coalesce" => ("at least 1 argument", 1..=usize::MAX),
            "range" | "substring" => ("2 or 3 arguments", 2..=3),
            "left" | "right" | "split" | "atan2" | "percentiledisc" | "percentilecont" => {
                ("2 arguments", 2..=2)
            }
            "replace" => ("3 arguments", 3..=3),
            _ => ("1 argument", 1..=1),
        };
        if !allowed.contains(&args.len()) {
            return Err(err(format!(
                "{name}() takes {expected}, got {}",
                args.len()
            )));
        }
        if aggregate && args.iter().any(has_aggregate) {
            return Err(err("aggregates cannot be nested"));
        }
    }
    if let Expr::ListComp { filter, map, .. } = e
        && filter.iter().chain(map).any(|x| has_aggregate(x))
    {
        return Err(err("aggregates are not allowed in a list comprehension"));
    }
    if let Expr::Quantified { pred, .. } = e
        && has_aggregate(pred)
    {
        return Err(err("aggregates are not allowed in a list predicate"));
    }
    if let Expr::Collect(_, query) = e
        && query.clauses().any(|c| match &c.kind {
            ClauseKind::Return(p) => p.items.iter().any(|(x, _)| has_aggregate(x)),
            _ => false,
        })
    {
        return Err(err("aggregates are not allowed in a pattern comprehension"));
    }
    let operator = logical(e);
    for x in children(e) {
        check_functions(x)?;
        if let Some((operator, kind)) = operator.zip(literal_kind(x)) {
            return Err(err(format!("{operator} needs a boolean, got a {kind}")));
        }
    }
    Ok(())
}

/// How many operators of the chain `first rest...` the chain `e` covers, if the longer one
/// starts with it: `a + b` covers one of `a + b + c`, which is `(a + b) + c`.
fn covers(e: &Expr, first: &Expr, rest: &[(BinOp, Expr)]) -> Option<usize> {
    match e {
        Expr::Chain(f, r) if r.len() < rest.len() && **f == *first && r[..] == rest[..r.len()] => {
            Some(r.len())
        }
        _ => None,
    }
}

/// A repeated expression still means the same thing only if no local hides a free name
/// of the original (including names imported by its subqueries).
fn unshadowed(e: &Expr, bound: &[&str], imports: &[Vec<String>]) -> bool {
    let mut visible = true;
    if !bound.is_empty() {
        free_vars(e, imports, &mut |v| visible &= !bound.contains(&v));
    }
    visible
}

/// The first variable that `e` reads outside aggregate calls, outside the subexpressions equal
/// to one of `keys`, and for which `allowed` is false: a value that one result row cannot
/// determine after aggregation or `DISTINCT`.
pub(crate) fn ungrouped<'e>(
    e: &'e Expr,
    keys: &[&Expr],
    allowed: &dyn Fn(&str) -> bool,
    imports: &'e [Vec<String>],
) -> Option<&'e str> {
    fn walk<'e>(
        e: &'e Expr,
        keys: &[&Expr],
        allowed: &dyn Fn(&str) -> bool,
        imports: &'e [Vec<String>],
        bound: &mut Vec<&'e str>,
    ) -> Option<&'e str> {
        if keys
            .iter()
            .any(|&k| k == e && unshadowed(k, bound, imports))
        {
            return None;
        }
        match e {
            Expr::Var(_) | Expr::Exists(..) | Expr::Count(..) | Expr::Collect(..) => {
                reads(e, imports).iter().find_map(|v| {
                    let v = v.as_str();
                    (!bound.contains(&v)
                        && !allowed(v)
                        && !keys.contains(&&Expr::Var(v.to_owned())))
                    .then_some(v)
                })
            }
            Expr::Call { name, args, .. } => {
                if is_aggregate(name) {
                    None
                } else {
                    args.iter()
                        .find_map(|a| walk(a, keys, allowed, imports, bound))
                }
            }
            Expr::Chain(first, rest) => {
                // A key may be the start of the chain; the operands after it remain.
                let known = keys
                    .iter()
                    .filter_map(|k| {
                        let n = covers(k, first, rest)?;
                        unshadowed(k, bound, imports).then_some(n)
                    })
                    .max();
                let head = known.is_none().then_some(&**first);
                head.into_iter()
                    .chain(rest[known.unwrap_or(0)..].iter().map(|(_, x)| x))
                    .find_map(|x| walk(x, keys, allowed, imports, bound))
            }
            _ => parts(e).into_iter().find_map(|(var, x)| {
                with_local(bound, var, |b| walk(x, keys, allowed, imports, b))
            }),
        }
    }
    walk(e, keys, allowed, imports, &mut Vec::new())
}

/// `e` with every subexpression (outside aggregate calls) that equals the expression of a
/// projection item replaced by a reference to that item's column, so that `ORDER BY` and
/// `WHERE` after aggregation or `DISTINCT` read the projected value.
pub(crate) fn to_columns(e: &Expr, items: &[(Expr, String)], imports: &[Vec<String>]) -> Expr {
    rewrite(e, items, imports, &[])
}

fn rewrite(e: &Expr, items: &[(Expr, String)], imports: &[Vec<String>], bound: &[&str]) -> Expr {
    let usable = |x: &Expr, column: &str| !bound.contains(&column) && unshadowed(x, bound, imports);
    if let Some((_, column)) = items.iter().find(|(x, c)| x == e && usable(x, c)) {
        return Expr::Var(column.clone());
    }
    let visit = |x: &Expr| rewrite(x, items, imports, bound);
    let sub = |x: &Expr| Box::new(visit(x));
    let opt = |x: &Option<Box<Expr>>| x.as_ref().map(|x| sub(x));
    let operands = |xs: &[(BinOp, Expr)]| -> Vec<(BinOp, Expr)> {
        xs.iter().map(|(op, x)| (*op, visit(x))).collect()
    };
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
            args: args.iter().map(visit).collect(),
        },
        Expr::Prop(x, key) => Expr::Prop(sub(x), key.clone()),
        Expr::Index(a, b) => Expr::Index(sub(a), sub(b)),
        Expr::Slice(x, a, b) => Expr::Slice(sub(x), opt(a), opt(b)),
        Expr::List(xs) => Expr::List(xs.iter().map(visit).collect()),
        Expr::Map(xs) => Expr::Map(xs.iter().map(|(k, x)| (k.clone(), visit(x))).collect()),
        Expr::Neg(x) => Expr::Neg(sub(x)),
        Expr::Pos(x) => Expr::Pos(sub(x)),
        Expr::Not(x) => Expr::Not(sub(x)),
        Expr::Chain(first, rest) => {
            // The longest start of the chain that is an item, as its column.
            let start = items
                .iter()
                .filter_map(|(x, column)| {
                    let n = covers(x, first, rest)?;
                    usable(x, column).then_some((n, column))
                })
                .max_by_key(|(n, _)| *n);
            match start {
                Some((n, column)) => {
                    Expr::Chain(Box::new(Expr::Var(column.clone())), operands(&rest[n..]))
                }
                None => Expr::Chain(sub(first), operands(rest)),
            }
        }
        Expr::Compare(first, rest) => Expr::Compare(sub(first), operands(rest)),
        Expr::IsNull(x, negated) => Expr::IsNull(sub(x), *negated),
        Expr::HasLabels(x, labels) => Expr::HasLabels(sub(x), labels.clone()),
        Expr::Case {
            operand,
            whens,
            default,
        } => Expr::Case {
            operand: opt(operand),
            whens: whens.iter().map(|(w, t)| (visit(w), visit(t))).collect(),
            default: opt(default),
        },
        Expr::ListComp {
            var,
            list,
            filter,
            map,
        } => with_local(&mut bound.to_vec(), Some(var), |locals| {
            let body = |x: &Expr| Box::new(rewrite(x, items, imports, locals));
            Expr::ListComp {
                var: var.clone(),
                list: sub(list),
                filter: filter.as_deref().map(body),
                map: map.as_deref().map(body),
            }
        }),
        Expr::Quantified {
            kind,
            var,
            list,
            pred,
        } => with_local(&mut bound.to_vec(), Some(var), |locals| Expr::Quantified {
            kind: *kind,
            var: var.clone(),
            list: sub(list),
            pred: Box::new(rewrite(pred, items, imports, locals)),
        }),
        Expr::Call { .. }
        | Expr::Lit(_)
        | Expr::Null
        | Expr::Param(_)
        | Expr::Var(_)
        | Expr::Exists(..)
        | Expr::Count(..)
        | Expr::Collect(..) => e.clone(),
    }
}
