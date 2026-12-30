//! A group as text, with values in the place of variables: the pattern of a `SERVICE` inside `EXISTS`.
//!
//! `EXISTS` replaces "every occurrence of a variable v in pattern by μ(v)" (section 18.6 of SPARQL 1.1), also
//! where no value from outside reaches: under `MINUS`, in filters and in subqueries. The places where only a
//! variable may stand get what the evaluation here makes of them: a table keeps the rows that agree with the
//! value, and an assignment the solutions for which it gives the value or an error.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::{
    AggFunc, ArithOp, CmpOp, Elem, Expr, Form, Group, Path, Pred, Query, TermPat, TriplePattern,
    Values, Var,
};
use crate::rdf::{Iri, Literal, Term};

/// The text of `group` with these values. `names` are the variables of the group.
pub(super) fn substituted<'a>(
    group: &Group,
    values: &'a HashMap<Var, Term>,
    names: impl Iterator<Item = &'a Var>,
) -> String {
    let mut writer = Writer {
        values,
        names: names.collect(),
        made: 0,
        visible: None,
    };
    writer.group(group)
}

/// What has no solution.
const NOTHING: &str = "{ FILTER (false) }";

struct Writer<'a> {
    values: &'a HashMap<Var, Term>,
    names: HashSet<&'a Var>,
    /// The number of new variables.
    made: usize,
    /// In an `ORDER BY` that is written as an item of `SELECT`: the variables that grouping leaves.
    visible: Option<HashSet<Var>>,
}

impl Writer<'_> {
    fn fresh(&mut self) -> String {
        loop {
            self.made += 1;
            let name = format!("v{}", self.made);
            if !self.names.contains(&Var::from(name.as_str())) {
                return format!("?{name}");
            }
        }
    }

    fn var(&self, v: &Var) -> String {
        if let Some(value) = self.values.get(v) {
            return value.to_string();
        }
        // (Every blank node gets a new label, so that those without one get none that is there.)
        match (v.strip_prefix("_:#"), v.strip_prefix("_:")) {
            (Some(number), _) => format!("_:a{number}"),
            (None, Some(label)) => format!("_:b{label}"),
            (None, None) => format!("?{v}"),
        }
    }

    fn group(&mut self, g: &Group) -> String {
        let elems = match g {
            Group::SubSelect(q) => return format!("{{ {} }}", self.query(q)),
            Group::Elems(elems) => elems,
        };
        let (mut text, mut filters) = (String::new(), String::new());
        for e in elems {
            match e {
                Elem::Triples(ts) => {
                    for t in ts {
                        let Some(t) = self.triple(t) else {
                            return NOTHING.into();
                        };
                        text += &format!("{t} . ");
                    }
                }
                // (Filters stay outside of what an assignment encloses below.)
                Elem::Filter(e) => filters += &format!("FILTER ({}) ", self.expr(e)),
                Elem::Optional(g) => text += &format!("OPTIONAL {} ", self.group(g)),
                Elem::Minus(g) => text += &format!("MINUS {} ", self.group(g)),
                Elem::Union(gs) => {
                    let gs: Vec<String> = gs.iter().map(|g| self.group(g)).collect();
                    text += &format!("{} ", gs.join(" UNION "));
                }
                Elem::Graph(name, g) => {
                    let Some(name) = self.name(name) else {
                        return NOTHING.into();
                    };
                    text += &format!("GRAPH {name} {} ", self.group(g));
                }
                Elem::Service {
                    silent,
                    name,
                    group,
                    ..
                } => {
                    let silent = if *silent { "SILENT " } else { "" };
                    // What is no IRI is an error there too, as a variable without a value.
                    let name = self.name(name).unwrap_or_else(|| self.fresh());
                    text += &format!("SERVICE {silent}{name} {} ", self.group(group));
                }
                Elem::Bind(e, v, _) => text = self.assign(text, e, v),
                Elem::Values(values) => text += &format!("{} ", self.table(values)),
            }
        }
        format!("{{ {text}{filters}}}")
    }

    /// `before`, the elements of a group, and an assignment behind them.
    fn assign(&mut self, before: String, e: &Expr, v: &Var) -> String {
        let e = self.expr(e);
        match self.values.get(v) {
            Some(value) => format!("{{ {before}FILTER ({}) }} ", agrees(&e, value)),
            None => format!("{before}BIND ({e} AS ?{v}) "),
        }
    }

    fn table(&self, table: &Values) -> String {
        let values: Vec<Option<&Term>> = table.vars.iter().map(|v| self.values.get(v)).collect();
        let mut text = String::from("VALUES (");
        for (v, _) in table.vars.iter().zip(&values).filter(|(_, v)| v.is_none()) {
            let _ = write!(text, "?{v} ");
        }
        text += ") { ";
        for row in &table.rows {
            let mut cells = row.iter().zip(&values);
            if cells.any(|(cell, value)| matches!((cell, value), (Some(t), Some(v)) if t != *v)) {
                continue;
            }
            text += "(";
            for (cell, _) in row.iter().zip(&values).filter(|(_, v)| v.is_none()) {
                let _ = match cell {
                    Some(term) => write!(text, "{term} "),
                    None => write!(text, "UNDEF "),
                };
            }
            text += ") ";
        }
        text + "}"
    }

    // ----- triples: `None` if the values make something that no triple can have -----

    /// The name of a graph or of a service.
    fn name(&self, name: &TermPat) -> Option<String> {
        match name {
            TermPat::Var(v) => self.iri(v),
            other => self.term(other),
        }
    }

    /// A variable that stands for an IRI.
    fn iri(&self, v: &Var) -> Option<String> {
        let possible = matches!(self.values.get(v), None | Some(Term::Iri(_)));
        possible.then(|| self.var(v))
    }

    fn term(&self, t: &TermPat) -> Option<String> {
        Some(match t {
            TermPat::Var(v) => self.var(v),
            TermPat::Term(t) => t.to_string(),
            TermPat::Triple(t) => {
                let subject = match &t.subject {
                    TermPat::Var(v) if self.values.get(v).is_some_and(|t| !t.is_resource()) => {
                        return None;
                    }
                    other => self.term(other)?,
                };
                let (predicate, object) = (self.name(&t.predicate)?, self.term(&t.object)?);
                format!("<<( {subject} {predicate} {object} )>>")
            }
            TermPat::Blank(_) => unreachable!("blank nodes of patterns are variables"),
        })
    }

    fn triple(&self, t: &TriplePattern) -> Option<String> {
        let predicate = match &t.predicate {
            Pred::Var(v) => self.iri(v)?,
            Pred::Path(p) => path(p),
        };
        let (subject, object) = (self.term(&t.subject)?, self.term(&t.object)?);
        Some(format!("{subject} {predicate} {object}"))
    }

    // ----- subqueries -----

    fn query(&mut self, q: &Query) -> String {
        let Form::Select {
            distinct,
            reduced,
            projection,
        } = &q.form
        else {
            unreachable!("a subquery is a SELECT");
        };
        let grouped = q.is_grouped();
        let mut rest = self.grouping(q);
        let (mut items, mut names, mut conditions) = (Vec::new(), Vec::new(), Vec::new());
        for item in projection.iter().flatten() {
            let v = &item.var;
            match (&item.expr, self.values.get(v)) {
                (None, Some(_)) => {}
                (None, None) => {
                    items.push(format!("?{v}"));
                    names.push(format!("?{v}"));
                }
                (Some(e), None) => {
                    items.push(format!("({} AS ?{v})", self.expr(e)));
                    names.push(format!("?{v}"));
                }
                (Some(e), Some(value)) => {
                    let new = self.fresh();
                    items.push(format!("({} AS {new})", self.expr(e)));
                    conditions.push(format!("FILTER ({}) ", agrees(&new, value)));
                }
            }
        }
        if projection.is_none() {
            items.push("*".into());
        } else if names.is_empty() {
            // Something that has no value.
            let new = self.fresh();
            names.push(new.clone());
            if conditions.is_empty() {
                items.push(if grouped {
                    format!("(SAMPLE({new}) AS {})", self.fresh())
                } else {
                    new
                });
            }
        }
        let sliced = q.limit.is_some() || q.offset > 0;
        let mut order = String::new();
        if !conditions.is_empty() {
            // What does not agree has to go before the solutions are ordered and counted.
            if grouped {
                let aliases = q.group_by.iter().filter_map(|(e, alias)| match (e, alias) {
                    (_, Some((v, _))) | (Expr::Var(v), None) => Some(v),
                    _ => None,
                });
                let given = q.values.iter().flat_map(|values| &values.vars);
                let items = projection.iter().flatten().map(|item| &item.var);
                self.visible = Some(aliases.chain(given).chain(items).cloned().collect());
            }
            for o in q.order_by.iter().filter(|_| sliced) {
                let new = self.fresh();
                items.push(format!("({} AS {new})", self.expr(&o.expr)));
                order += &ordered(&new, o.descending);
            }
            self.visible = None;
            let values = q.values.as_ref().map(|values| self.table(values));
            let inner = format!(
                "SELECT {} WHERE {rest}{}",
                items.join(" "),
                values.unwrap_or_default()
            );
            rest = format!("{{ {{ {inner} }} {}}} ", conditions.concat());
            items = names;
        } else {
            for o in &q.order_by {
                order += &ordered(&format!("({})", self.expr(&o.expr)), o.descending);
            }
        }
        let modifier = match (distinct, reduced) {
            (true, _) => "DISTINCT ",
            (_, true) => "REDUCED ",
            _ => "",
        };
        let mut text = format!("SELECT {modifier}{} WHERE ", items.join(" "));
        // (`VALUES` comes last.)
        let values = match &q.values {
            Some(values) if conditions.is_empty() => self.table(values),
            _ => String::new(),
        };
        text += &rest;
        if !order.is_empty() {
            text += &format!("ORDER BY {order}");
        }
        if let Some(limit) = q.limit {
            text += &format!("LIMIT {limit} ");
        }
        if q.offset > 0 {
            text += &format!("OFFSET {} ", q.offset);
        }
        text + &values
    }

    /// The pattern of a query, `GROUP BY` and `HAVING`.
    fn grouping(&mut self, q: &Query) -> String {
        let mut pattern = self.group(&q.pattern);
        let assigned = q.group_by.iter().filter_map(|(_, alias)| alias.as_ref());
        // "GROUP BY (?x + ?y AS ?z) ... is equivalent to { ... BIND (?x + ?y AS ?z) } GROUP BY ?z"
        let first = assigned.clone().any(|(v, _)| self.values.contains_key(v));
        if first {
            pattern += " ";
        }
        let mut keys = String::new();
        for (e, alias) in &q.group_by {
            match (e, alias) {
                (_, Some((v, _))) if first => {
                    pattern = self.assign(pattern, e, v);
                    keys += &self.key(v);
                }
                (_, Some((v, _))) => keys += &format!("({} AS ?{v}) ", self.expr(e)),
                (Expr::Var(v), None) => keys += &self.key(v),
                (_, None) => keys += &format!("({}) ", self.expr(e)),
            }
        }
        let mut text = if first {
            format!("{{ {pattern}}} ")
        } else {
            pattern + " "
        };
        if !keys.is_empty() {
            text += &format!("GROUP BY {keys}");
        }
        for (i, (e, _)) in q.having.iter().enumerate() {
            let word = if i == 0 { "HAVING " } else { "" };
            text += &format!("{word}({}) ", self.expr(e));
        }
        text
    }

    fn key(&self, v: &Var) -> String {
        match self.values.get(v) {
            Some(value) => format!("({value}) "),
            None => format!("?{v} "),
        }
    }

    // ----- expressions: in parentheses if they have more than one part -----

    fn list(&mut self, es: &[Expr], between: &str) -> String {
        let es: Vec<String> = es.iter().map(|e| self.expr(e)).collect();
        es.join(between)
    }

    fn expr(&mut self, e: &Expr) -> String {
        match e {
            Expr::Var(v) => match &self.visible {
                Some(visible) if !visible.contains(v) && !self.values.contains_key(v) => {
                    format!("SAMPLE(?{v})")
                }
                _ => self.var(v),
            },
            Expr::Term(t) => t.to_string(),
            Expr::Or(es) => format!("({})", self.list(es, " || ")),
            Expr::And(es) => format!("({})", self.list(es, " && ")),
            Expr::Not(e) => format!("(! {})", self.expr(e)),
            Expr::Neg(e) => format!("(- {})", self.expr(e)),
            Expr::Plus(e) => format!("(+ {})", self.expr(e)),
            Expr::Cmp(op, a, b) => {
                let op = match op {
                    CmpOp::Eq => "=",
                    CmpOp::Ne => "!=",
                    CmpOp::Lt => "<",
                    CmpOp::Gt => ">",
                    CmpOp::Le => "<=",
                    CmpOp::Ge => ">=",
                };
                format!("({} {op} {})", self.expr(a), self.expr(b))
            }
            Expr::In(e, list, negated) => {
                let not = if *negated { "NOT " } else { "" };
                format!("({} {not}IN ({}))", self.expr(e), self.list(list, ", "))
            }
            Expr::Arith(e, rest) => {
                let mut text = format!("({}", self.expr(e));
                for (op, e) in rest {
                    let op = match op {
                        ArithOp::Add => "+",
                        ArithOp::Sub => "-",
                        ArithOp::Mul => "*",
                        ArithOp::Div => "/",
                    };
                    text += &format!(" {op} {}", self.expr(e));
                }
                text + ")"
            }
            Expr::Bound(v) if self.values.contains_key(v) => "true".into(),
            Expr::Bound(v) => format!("BOUND(?{v})"),
            Expr::Builtin(f, args) => format!("{}({})", f.name(), self.list(args, ", ")),
            Expr::Function(iri, args) => format!("<{}>({})", iri.as_str(), self.list(args, ", ")),
            Expr::Exists(g, negated) => {
                let visible = self.visible.take();
                let text = self.group(g);
                self.visible = visible;
                let not = if *negated { "NOT " } else { "" };
                format!("({not}EXISTS {text})")
            }
            Expr::Aggregate(a) => {
                let visible = self.visible.take();
                let over = match &a.expr {
                    Some(e) => self.expr(e),
                    None => "*".into(),
                };
                self.visible = visible;
                let distinct = if a.distinct { "DISTINCT " } else { "" };
                let separator = match &a.separator {
                    Some(s) => format!("; SEPARATOR = {}", Term::from(Literal::string(s))),
                    None => String::new(),
                };
                let name = match a.func {
                    AggFunc::GroupConcat => "GROUP_CONCAT".into(),
                    f => format!("{f:?}").to_uppercase(),
                };
                format!("{name}({distinct}{over}{separator})")
            }
        }
    }
}

/// Whether an assignment leaves a solution whose variable has the value already.
fn agrees(e: &str, value: &Term) -> String {
    format!("COALESCE(sameTerm({e}, {value}), true)")
}

fn ordered(e: &str, descending: bool) -> String {
    let word = if descending { "DESC" } else { "ASC" };
    format!("{word}({e}) ")
}

fn path(p: &Path) -> String {
    let list = |ps: &[Path], between: &str| {
        let ps: Vec<String> = ps.iter().map(path).collect();
        format!("({})", ps.join(between))
    };
    match p {
        Path::Iri(p) => format!("<{}>", p.as_str()),
        Path::Inverse(p) => format!("(^{})", path(p)),
        Path::Sequence(ps) => list(ps, "/"),
        Path::Alternative(ps) => list(ps, "|"),
        Path::ZeroOrMore(p) => format!("({}*)", path(p)),
        Path::OneOrMore(p) => format!("({}+)", path(p)),
        Path::ZeroOrOne(p) => format!("({}?)", path(p)),
        Path::Negated(ps) => {
            let one = |(p, inverse): &(_, bool)| {
                let inverse = if *inverse { "^" } else { "" };
                format!("{inverse}<{}>", Iri::as_str(p))
            };
            let ps: Vec<String> = ps.iter().map(one).collect();
            format!("!({})", ps.join("|"))
        }
    }
}
