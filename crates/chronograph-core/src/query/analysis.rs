//! Static analysis of expressions: aggregates, free variables, parameters and calls, checked
//! before any row is evaluated.

use std::collections::{BTreeMap, BTreeSet};

use super::syntax::{BinOp, Clause, ClauseKind, Expr, Pattern, RemoveItem, SetItem, SingleQuery};
use super::value::err;
use crate::attrs::Value;
use crate::error::{Error, Result};

pub(crate) const AGGREGATES: [&str; 6] = ["count", "sum", "avg", "min", "max", "collect"];

/// Scalar functions (names in lowercase).
pub(crate) const FUNCTIONS: [&str; 35] = [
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

pub(crate) fn is_aggregate(name: &str) -> bool {
    AGGREGATES.contains(&name)
}

/// The direct subexpressions of `e` (not those of subqueries).
pub(crate) fn children(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Lit(_) | Expr::Null | Expr::Param(_) | Expr::Var(_) | Expr::Exists(_) => Vec::new(),
        Expr::Prop(x, _)
        | Expr::Neg(x)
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
        Expr::ListComp {
            list, filter, map, ..
        } => std::iter::once(&**list)
            .chain(filter.as_deref())
            .chain(map.as_deref())
            .collect(),
        Expr::Quantified { list, pred, .. } => vec![list, pred],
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

/// Every subquery `e` tests (`EXISTS`), outside nested subqueries.
pub(crate) fn subqueries(e: &Expr, out: &mut Vec<usize>) {
    if let Expr::Exists(k) = e {
        out.push(*k);
    }
    for c in children(e) {
        subqueries(c, out);
    }
}

/// Calls `read` for every variable that `e` reads and does not bind itself (comprehension
/// variables are bound inside their comprehension), in order of appearance. `imports[k]` lists
/// the outer variables subquery `k` reads.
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
        match e {
            Expr::Var(v) if !bound.contains(&v.as_str()) => read(v),
            Expr::Exists(k) => {
                let imported = imports.get(*k).into_iter().flatten();
                for v in imported.filter(|v| !bound.contains(&v.as_str())) {
                    read(v);
                }
            }
            Expr::ListComp {
                var,
                list,
                filter,
                map,
            } => {
                walk(list, imports, bound, read);
                bound.push(var);
                for x in filter.iter().chain(map) {
                    walk(x, imports, bound, read);
                }
                bound.pop();
            }
            Expr::Quantified {
                var, list, pred, ..
            } => {
                walk(list, imports, bound, read);
                bound.push(var);
                walk(pred, imports, bound, read);
                bound.pop();
            }
            other => {
                for c in children(other) {
                    walk(c, imports, bound, read);
                }
            }
        }
    }
    walk(e, imports, &mut Vec::new(), read);
}

/// Every variable name mentioned anywhere in `query`, its subqueries included: the candidates
/// for the outer variables a subquery reads.
pub(crate) fn mentioned(query: &SingleQuery, subs: &[SingleQuery], out: &mut BTreeSet<String>) {
    fn expr(e: &Expr, subs: &[SingleQuery], out: &mut BTreeSet<String>) {
        match e {
            Expr::Var(v) => {
                out.insert(v.clone());
            }
            Expr::Exists(k) => {
                if let Some(q) = subs.get(*k) {
                    mentioned(q, subs, out);
                }
            }
            other => {
                for c in children(other) {
                    expr(c, subs, out);
                }
            }
        }
    }

    fn pattern(p: &Pattern, subs: &[SingleQuery], out: &mut BTreeSet<String>) {
        let nodes = std::iter::once(&p.start).chain(p.steps.iter().map(|(_, n)| n));
        for n in nodes {
            out.extend(n.var.clone());
            for (_, e) in &n.props {
                expr(e, subs, out);
            }
        }
        for (r, _) in &p.steps {
            out.extend(r.var.clone());
            for (_, e) in &r.props {
                expr(e, subs, out);
            }
        }
    }

    fn clause(c: &Clause, subs: &[SingleQuery], out: &mut BTreeSet<String>) {
        match &c.kind {
            ClauseKind::Match {
                patterns, filter, ..
            } => {
                patterns.iter().for_each(|p| pattern(p, subs, out));
                filter.iter().for_each(|e| expr(e, subs, out));
            }
            ClauseKind::Unwind { expr: e, var } => {
                expr(e, subs, out);
                out.insert(var.clone());
            }
            ClauseKind::With(p) | ClauseKind::Return(p) => {
                for (e, _) in &p.items {
                    expr(e, subs, out);
                }
                for (e, _) in &p.order {
                    expr(e, subs, out);
                }
                for e in p.skip.iter().chain(&p.limit).chain(&p.filter) {
                    expr(e, subs, out);
                }
            }
            ClauseKind::Create(patterns) => patterns.iter().for_each(|p| pattern(p, subs, out)),
            ClauseKind::Merge {
                pattern: p,
                on_create,
                on_match,
            } => {
                pattern(p, subs, out);
                for item in on_create.iter().chain(on_match) {
                    set_item(item, subs, out);
                }
            }
            ClauseKind::Set(items) => items.iter().for_each(|i| set_item(i, subs, out)),
            ClauseKind::Remove(items) => {
                for item in items {
                    match item {
                        RemoveItem::Property { target, .. } => expr(target, subs, out),
                        RemoveItem::Labels { var, .. } => {
                            out.insert(var.clone());
                        }
                    }
                }
            }
            ClauseKind::Delete { targets, .. } => {
                targets.iter().for_each(|e| expr(e, subs, out));
            }
            ClauseKind::Foreach { var, list, body } => {
                expr(list, subs, out);
                out.insert(var.clone());
                body.iter().for_each(|c| clause(c, subs, out));
            }
        }
    }

    fn set_item(item: &SetItem, subs: &[SingleQuery], out: &mut BTreeSet<String>) {
        match item {
            SetItem::Property { target, value, .. } => {
                expr(target, subs, out);
                expr(value, subs, out);
            }
            SetItem::Replace { var, value } | SetItem::Merge { var, value } => {
                out.insert(var.clone());
                expr(value, subs, out);
            }
            SetItem::Labels { var, .. } => {
                out.insert(var.clone());
            }
        }
    }
    for c in &query.clauses {
        clause(c, subs, out);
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

/// `Error` for a call of an unknown function anywhere in `e`, a call with the wrong number of
/// arguments or a `*` or `DISTINCT` the function does not take, and an aggregate inside another
/// one or repeated by a comprehension: checked before any row is evaluated.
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
    children(e).into_iter().try_for_each(check_functions)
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
        if keys.contains(&e) {
            return None;
        }
        let free = |v: &'e str, bound: &[&'e str]| {
            let key = Expr::Var(v.to_owned());
            (!bound.contains(&v) && !allowed(v) && !keys.contains(&&key)).then_some(v)
        };
        match e {
            Expr::Var(v) => free(v, bound),
            Expr::Exists(k) => imports
                .get(*k)
                .into_iter()
                .flatten()
                .find_map(|v| free(v, bound)),
            Expr::Call { name, args, .. } => {
                if is_aggregate(name) {
                    None
                } else {
                    args.iter()
                        .find_map(|a| walk(a, keys, allowed, imports, bound))
                }
            }
            Expr::ListComp {
                var,
                list,
                filter,
                map,
            } => walk(list, keys, allowed, imports, bound).or_else(|| {
                bound.push(var);
                let found = filter
                    .iter()
                    .chain(map)
                    .find_map(|x| walk(x, keys, allowed, imports, bound));
                bound.pop();
                found
            }),
            Expr::Quantified {
                var, list, pred, ..
            } => walk(list, keys, allowed, imports, bound).or_else(|| {
                bound.push(var);
                let found = walk(pred, keys, allowed, imports, bound);
                bound.pop();
                found
            }),
            Expr::Chain(first, rest) => {
                // A key may be the start of the chain; the operands after it remain.
                let known = keys.iter().filter_map(|k| covers(k, first, rest)).max();
                let head = known.is_none().then_some(&**first);
                head.into_iter()
                    .chain(rest[known.unwrap_or(0)..].iter().map(|(_, x)| x))
                    .find_map(|x| walk(x, keys, allowed, imports, bound))
            }
            other => children(other)
                .into_iter()
                .find_map(|x| walk(x, keys, allowed, imports, bound)),
        }
    }
    walk(e, keys, allowed, imports, &mut Vec::new())
}

/// `e` with every subexpression (outside aggregate calls) that equals the expression of a
/// projection item replaced by a reference to that item's column, so that `ORDER BY` and
/// `WHERE` after aggregation or `DISTINCT` read the projected value.
pub(crate) fn to_columns(e: &Expr, items: &[(Expr, String)]) -> Expr {
    if let Some((_, column)) = items.iter().find(|(x, _)| x == e) {
        return Expr::Var(column.clone());
    }
    let sub = |x: &Expr| Box::new(to_columns(x, items));
    let opt = |x: &Option<Box<Expr>>| x.as_ref().map(|x| sub(x));
    let operands = |xs: &[(BinOp, Expr)]| -> Vec<(BinOp, Expr)> {
        xs.iter()
            .map(|(op, x)| (*op, to_columns(x, items)))
            .collect()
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
            args: args.iter().map(|a| to_columns(a, items)).collect(),
        },
        Expr::Prop(x, key) => Expr::Prop(sub(x), key.clone()),
        Expr::Index(a, b) => Expr::Index(sub(a), sub(b)),
        Expr::Slice(x, a, b) => Expr::Slice(sub(x), opt(a), opt(b)),
        Expr::List(xs) => Expr::List(xs.iter().map(|x| to_columns(x, items)).collect()),
        Expr::Map(xs) => Expr::Map(
            xs.iter()
                .map(|(k, x)| (k.clone(), to_columns(x, items)))
                .collect(),
        ),
        Expr::Neg(x) => Expr::Neg(sub(x)),
        Expr::Not(x) => Expr::Not(sub(x)),
        Expr::Chain(first, rest) => {
            // The longest start of the chain that is an item, as its column.
            let start = items
                .iter()
                .filter_map(|(x, column)| Some((covers(x, first, rest)?, column)))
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
            whens: whens
                .iter()
                .map(|(w, t)| (to_columns(w, items), to_columns(t, items)))
                .collect(),
            default: opt(default),
        },
        // A comprehension binds its own variable, which a column must not capture.
        Expr::ListComp { .. }
        | Expr::Quantified { .. }
        | Expr::Call { .. }
        | Expr::Lit(_)
        | Expr::Null
        | Expr::Param(_)
        | Expr::Var(_)
        | Expr::Exists(_) => e.clone(),
    }
}
