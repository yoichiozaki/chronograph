//! Translation of the abstract syntax into the SPARQL algebra (section 18.2), with variables
//! numbered as slots of a solution and the syntactic checks of scope and grouping.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::ast::{
    self, AggFunc, ArithOp, Builtin, CmpOp, Elem, Expr, Form, Group, Path, Pred, TermPat, Var,
};
use super::store::{Store, Tid, UNBOUND};
use crate::error::{Error, Result};
use crate::rdf::{Term, xsd};

/// A variable's position in a solution.
pub(crate) type Slot = usize;

/// The projected variables of a query and their slots.
pub(crate) type Columns = Vec<(Arc<str>, Slot)>;

/// A position of a triple pattern: a variable or a term.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PTerm {
    Var(Slot),
    Const(Tid),
}

/// A triple pattern.
#[derive(Clone, Debug)]
pub(crate) struct TriplePat {
    pub(crate) s: PTerm,
    pub(crate) p: PTerm,
    pub(crate) o: PTerm,
}

/// A property path evaluated natively (the operators the algebra keeps as paths, and what is
/// inside them).
#[derive(Clone, Debug)]
pub(crate) enum PathOp {
    Link(Tid),
    Inverse(Box<PathOp>),
    Seq(Vec<PathOp>),
    Alt(Vec<PathOp>),
    ZeroOrMore(Box<PathOp>),
    OneOrMore(Box<PathOp>),
    ZeroOrOne(Box<PathOp>),
    /// Forward and inverse IRIs excluded.
    Negated(Vec<Tid>, Vec<Tid>),
}

/// One member of a basic graph pattern.
#[derive(Clone, Debug)]
pub(crate) enum Atom {
    Triple(TriplePat),
    Path(PTerm, PathOp, PTerm),
}

impl Atom {
    pub(crate) fn terms(&self) -> Vec<PTerm> {
        match self {
            Atom::Triple(t) => vec![t.s, t.p, t.o],
            Atom::Path(s, _, o) => vec![*s, *o],
        }
    }
}

/// A compiled expression.
#[derive(Clone, Debug)]
pub(crate) enum CExpr {
    Var(Slot),
    Const(Tid),
    Or(Box<CExpr>, Box<CExpr>),
    And(Box<CExpr>, Box<CExpr>),
    Not(Box<CExpr>),
    Cmp(CmpOp, Box<CExpr>, Box<CExpr>),
    In(Box<CExpr>, Vec<CExpr>, bool),
    Arith(ArithOp, Box<CExpr>, Box<CExpr>),
    Neg(Box<CExpr>),
    Plus(Box<CExpr>),
    Bound(Slot),
    Builtin(Builtin, Vec<CExpr>),
    /// A cast to an XSD datatype.
    Cast(&'static str, Box<CExpr>),
    /// A function this engine does not know: always an evaluation error.
    Unknown,
    Exists(Box<Op>, bool),
}

/// An aggregate of a group.
#[derive(Clone, Debug)]
pub(crate) struct Agg {
    pub(crate) func: AggFunc,
    pub(crate) distinct: bool,
    pub(crate) expr: Option<CExpr>,
    pub(crate) separator: String,
}

/// An algebra operator.
#[derive(Clone, Debug)]
pub(crate) enum Op {
    /// One solution that binds nothing.
    Unit,
    Bgp(Vec<Atom>),
    Join(Box<Op>, Box<Op>),
    LeftJoin(Box<Op>, Box<Op>, Option<CExpr>),
    Filter(Vec<CExpr>, Box<Op>),
    Union(Vec<Op>),
    Minus(Box<Op>, Box<Op>),
    Graph(PTerm, Box<Op>),
    /// Assigns the expressions to their slots in order, in each solution.
    Extend(Box<Op>, Vec<(Slot, CExpr)>),
    Table(Vec<Slot>, Vec<Vec<Tid>>),
    /// `SERVICE`: evaluation fails with this message unless `SILENT` (then it is `Unit`).
    Service(bool, String),
    Group {
        input: Box<Op>,
        keys: Vec<(CExpr, Slot)>,
        aggs: Vec<(Slot, Agg)>,
    },
    OrderBy(Box<Op>, Vec<(CExpr, bool)>),
    /// Keeps the `from` slots (copied to `to`) and clears every other slot.
    Project(Box<Op>, Vec<(Slot, Slot)>),
    Distinct(Box<Op>),
    Slice(Box<Op>, u64, Option<u64>),
}

/// The graphs a query reads: `FROM` (the default graph is their merge) and `FROM NAMED`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DatasetSpec {
    pub(crate) default: Option<Vec<Arc<str>>>,
    pub(crate) named: Option<Vec<Arc<str>>>,
}

/// A template triple with its positions compiled.
#[derive(Clone, Debug)]
pub(crate) enum TPos {
    Var(Slot),
    Const(Term),
    Blank(Arc<str>),
}

/// A compiled template triple (CONSTRUCT or update).
#[derive(Clone, Debug)]
pub(crate) struct TTriple {
    pub(crate) s: TPos,
    pub(crate) p: TPos,
    pub(crate) o: TPos,
    pub(crate) g: Option<TPos>,
}

/// What a query returns.
#[derive(Clone, Debug)]
pub(crate) enum Output {
    /// Column names and slots.
    Select(Vec<(Arc<str>, Slot)>),
    Ask,
    Construct(Vec<TTriple>),
    Describe(Vec<TPos>),
}

/// A compiled query.
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub(crate) op: Op,
    pub(crate) slots: usize,
    pub(crate) output: Output,
    pub(crate) dataset: Option<DatasetSpec>,
}

fn err<T>(position: usize, message: impl Into<String>) -> Result<T> {
    Err(Error::QuerySyntax {
        message: message.into(),
        position,
    })
}

pub(crate) struct Translator<'s> {
    pub(crate) store: &'s mut Store,
    pub(crate) names: Vec<Arc<str>>,
    scopes: Vec<HashMap<Var, Slot>>,
    hidden: usize,
    /// The initial solution of the outermost group (query parameters) and its variables.
    initial: Option<(Op, Vec<Var>)>,
    params: Vec<Var>,
}

impl<'s> Translator<'s> {
    pub(crate) fn new(store: &'s mut Store) -> Translator<'s> {
        Translator {
            store,
            names: Vec::new(),
            scopes: vec![HashMap::new()],
            hidden: 0,
            initial: None,
            params: Vec::new(),
        }
    }

    /// Makes `bindings` the initial solution of the outermost group pattern.
    pub(crate) fn set_initial(&mut self, bindings: &[(Var, Term)]) {
        if bindings.is_empty() {
            return;
        }
        let values = ast::Values {
            vars: bindings.iter().map(|(v, _)| v.clone()).collect(),
            rows: vec![bindings.iter().map(|(_, t)| Some(t.clone())).collect()],
        };
        let table = self.table(&values);
        self.params = values.vars.clone();
        self.initial = Some((table, values.vars));
    }

    /// The slot of variable `v` in the current scope.
    pub(crate) fn slot(&mut self, v: &Var) -> Slot {
        if let Some(&s) = self.scopes.last().expect("a scope").get(v) {
            return s;
        }
        let s = self.names.len();
        self.names.push(v.clone());
        self.scopes
            .last_mut()
            .expect("a scope")
            .insert(v.clone(), s);
        s
    }

    fn fresh(&mut self) -> Slot {
        self.hidden += 1;
        let s = self.names.len();
        self.names.push(format!("_:%{}", self.hidden).into());
        s
    }

    fn pterm(&mut self, t: &TermPat) -> PTerm {
        match t {
            TermPat::Var(v) => PTerm::Var(self.slot(v)),
            TermPat::Term(t) => PTerm::Const(self.store.intern(t)),
            TermPat::Blank(_) => unreachable!("graph patterns have no template blank nodes"),
        }
    }

    // ----- graph patterns -----

    pub(crate) fn group(&mut self, g: &Group) -> Result<Op> {
        let start = self.initial.take();
        match g {
            Group::SubSelect(q) => {
                let sub = self.subquery(q)?;
                Ok(match start {
                    Some((t, _)) => join(t, sub),
                    None => sub,
                })
            }
            Group::Elems(elems) => self.elems(elems, start),
        }
    }

    fn elems(&mut self, elems: &[Elem], start: Option<(Op, Vec<Var>)>) -> Result<Op> {
        let mut filters = Vec::new();
        let mut in_scope: HashSet<Var> = HashSet::new();
        let mut g = match start {
            Some((t, vars)) => {
                in_scope.extend(vars);
                t
            }
            None => Op::Unit,
        };
        for e in elems {
            match e {
                Elem::Triples(ts) => {
                    for t in ts {
                        for v in [&t.subject, &t.object].into_iter().filter_map(TermPat::var) {
                            in_scope.insert(v.clone());
                        }
                        if let Pred::Var(v) = &t.predicate {
                            in_scope.insert(v.clone());
                        }
                    }
                    let (bgp, extra) = self.bgp(ts)?;
                    g = join_bgp(g, bgp);
                    for x in extra {
                        g = join(g, x);
                    }
                }
                Elem::Filter(f) => filters.push(self.expr(f)?),
                Elem::Optional(p) => {
                    in_scope.extend(scope_vars_group(p));
                    let a = self.group(p)?;
                    g = match a {
                        Op::Filter(fs, inner) => {
                            Op::LeftJoin(Box::new(g), inner, Some(conjunction(fs)))
                        }
                        a => Op::LeftJoin(Box::new(g), Box::new(a), None),
                    };
                }
                Elem::Minus(p) => {
                    let a = self.group(p)?;
                    g = Op::Minus(Box::new(g), Box::new(a));
                }
                Elem::Union(groups) => {
                    for p in groups {
                        in_scope.extend(scope_vars_group(p));
                    }
                    let mut ops = groups
                        .iter()
                        .map(|p| self.group(p))
                        .collect::<Result<Vec<_>>>()?;
                    let u = if ops.len() == 1 {
                        ops.pop().expect("one group")
                    } else {
                        Op::Union(ops)
                    };
                    g = join(g, u);
                }
                Elem::Graph(name, p) => {
                    if let TermPat::Var(v) = name {
                        in_scope.insert(v.clone());
                    }
                    in_scope.extend(scope_vars_group(p));
                    let name = self.pterm(name);
                    let inner = self.group(p)?;
                    g = join(g, Op::Graph(name, Box::new(inner)));
                }
                Elem::Service { silent, name, .. } => {
                    let what = match name {
                        TermPat::Term(t) => t.to_string(),
                        TermPat::Var(v) => format!("?{v}"),
                        TermPat::Blank(b) => format!("_:{b}"),
                    };
                    g = join(
                        g,
                        Op::Service(
                            *silent,
                            format!(
                                "SERVICE {what} is not supported (federated queries need a network)"
                            ),
                        ),
                    );
                }
                Elem::Bind(expr, v, at) => {
                    if in_scope.contains(v) {
                        return err(
                            *at,
                            format!("BIND assigns ?{v}, which is already in scope in its group"),
                        );
                    }
                    let e = self.expr(expr)?;
                    let s = self.slot(v);
                    in_scope.insert(v.clone());
                    g = match g {
                        Op::Extend(inner, mut items) => {
                            items.push((s, e));
                            Op::Extend(inner, items)
                        }
                        g => Op::Extend(Box::new(g), vec![(s, e)]),
                    };
                }
                Elem::Values(values) => {
                    in_scope.extend(values.vars.iter().cloned());
                    let t = self.table(values);
                    g = join(g, t);
                }
            }
        }
        if !filters.is_empty() {
            g = Op::Filter(filters, Box::new(g));
        }
        Ok(g)
    }

    pub(crate) fn table(&mut self, values: &ast::Values) -> Op {
        let slots: Vec<Slot> = values.vars.iter().map(|v| self.slot(v)).collect();
        let rows = values
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|t| t.as_ref().map_or(UNBOUND, |t| self.store.intern(t)))
                    .collect()
            })
            .collect();
        Op::Table(slots, rows)
    }

    /// A basic graph pattern with paths: triples and native paths, plus the unions that
    /// alternatives translate to (to be joined).
    fn bgp(&mut self, ts: &[ast::TriplePattern]) -> Result<(Vec<Atom>, Vec<Op>)> {
        let mut atoms = Vec::new();
        let mut extra = Vec::new();
        for t in ts {
            let s = self.pterm(&t.subject);
            let o = self.pterm(&t.object);
            match &t.predicate {
                Pred::Var(v) => {
                    let p = PTerm::Var(self.slot(v));
                    atoms.push(Atom::Triple(TriplePat { s, p, o }));
                }
                Pred::Path(path) => self.path_atoms(s, path, o, &mut atoms, &mut extra)?,
            }
        }
        Ok((atoms, extra))
    }

    /// Section 18.2.2.4: links and inverse links are triples, sequences are joins over hidden
    /// variables, alternatives are unions, and the other operators stay paths.
    fn path_atoms(
        &mut self,
        s: PTerm,
        path: &Path,
        o: PTerm,
        atoms: &mut Vec<Atom>,
        extra: &mut Vec<Op>,
    ) -> Result<()> {
        match path {
            Path::Iri(i) => {
                let p = PTerm::Const(self.store.intern(&Term::Iri(i.clone())));
                atoms.push(Atom::Triple(TriplePat { s, p, o }));
            }
            Path::Inverse(inner) => self.path_atoms(o, inner, s, atoms, extra)?,
            Path::Sequence(items) => {
                let mut from = s;
                for (k, item) in items.iter().enumerate() {
                    let to = if k + 1 == items.len() {
                        o
                    } else {
                        PTerm::Var(self.fresh())
                    };
                    self.path_atoms(from, item, to, atoms, extra)?;
                    from = to;
                }
            }
            Path::Alternative(items) => {
                let mut branches = Vec::new();
                for item in items {
                    let (mut a, mut x) = (Vec::new(), Vec::new());
                    self.path_atoms(s, item, o, &mut a, &mut x)?;
                    let mut op = Op::Bgp(a);
                    for e in x {
                        op = join(op, e);
                    }
                    branches.push(op);
                }
                extra.push(Op::Union(branches));
            }
            _ => {
                let p = self.path_op(path);
                atoms.push(Atom::Path(s, p, o));
            }
        }
        Ok(())
    }

    fn path_op(&mut self, path: &Path) -> PathOp {
        match path {
            Path::Iri(i) => PathOp::Link(self.store.intern(&Term::Iri(i.clone()))),
            Path::Inverse(p) => PathOp::Inverse(Box::new(self.path_op(p))),
            Path::Sequence(ps) => PathOp::Seq(ps.iter().map(|p| self.path_op(p)).collect()),
            Path::Alternative(ps) => PathOp::Alt(ps.iter().map(|p| self.path_op(p)).collect()),
            Path::ZeroOrMore(p) => PathOp::ZeroOrMore(Box::new(self.path_op(p))),
            Path::OneOrMore(p) => PathOp::OneOrMore(Box::new(self.path_op(p))),
            Path::ZeroOrOne(p) => PathOp::ZeroOrOne(Box::new(self.path_op(p))),
            Path::Negated(set) => {
                let mut fwd = Vec::new();
                let mut inv = Vec::new();
                for (i, inverse) in set {
                    let t = self.store.intern(&Term::Iri(i.clone()));
                    if *inverse { inv.push(t) } else { fwd.push(t) }
                }
                PathOp::Negated(fwd, inv)
            }
        }
    }

    // ----- expressions -----

    pub(crate) fn expr(&mut self, e: &Expr) -> Result<CExpr> {
        self.expr_with(e, &mut |_, _| {
            Err(Error::QuerySyntax {
                message: "aggregates are only allowed in SELECT, HAVING and ORDER BY".into(),
                position: 0,
            })
        })
    }

    /// Compiles `e`; `agg` compiles an aggregate (in order of appearance) and returns the
    /// slot that holds its value.
    fn expr_with(
        &mut self,
        e: &Expr,
        agg: &mut dyn FnMut(&mut Translator<'s>, &ast::Aggregate) -> Result<Slot>,
    ) -> Result<CExpr> {
        let mut rec = |t: &mut Translator<'s>, x: &Expr| t.expr_with(x, agg);
        Ok(match e {
            Expr::Var(v) => CExpr::Var(self.slot(v)),
            Expr::Term(t) => CExpr::Const(self.store.intern(t)),
            Expr::Or(a, b) => CExpr::Or(Box::new(rec(self, a)?), Box::new(rec(self, b)?)),
            Expr::And(a, b) => CExpr::And(Box::new(rec(self, a)?), Box::new(rec(self, b)?)),
            Expr::Not(a) => CExpr::Not(Box::new(rec(self, a)?)),
            Expr::Cmp(op, a, b) => {
                CExpr::Cmp(*op, Box::new(rec(self, a)?), Box::new(rec(self, b)?))
            }
            Expr::In(a, list, neg) => {
                let a = rec(self, a)?;
                let list = list.iter().map(|x| rec(self, x)).collect::<Result<_>>()?;
                CExpr::In(Box::new(a), list, *neg)
            }
            Expr::Arith(op, a, b) => {
                CExpr::Arith(*op, Box::new(rec(self, a)?), Box::new(rec(self, b)?))
            }
            Expr::Neg(a) => CExpr::Neg(Box::new(rec(self, a)?)),
            Expr::Plus(a) => CExpr::Plus(Box::new(rec(self, a)?)),
            Expr::Bound(v) => CExpr::Bound(self.slot(v)),
            Expr::Builtin(b, args) => {
                let args = args.iter().map(|x| rec(self, x)).collect::<Result<_>>()?;
                CExpr::Builtin(*b, args)
            }
            Expr::Function(iri, args) => {
                let cast = cast_target(iri.as_str());
                match cast {
                    Some(dt) if args.len() == 1 => CExpr::Cast(dt, Box::new(rec(self, &args[0])?)),
                    _ => CExpr::Unknown,
                }
            }
            Expr::Exists(g, not) => CExpr::Exists(Box::new(self.group(g)?), *not),
            Expr::Aggregate(a) => CExpr::Var(agg(self, a)?),
        })
    }

    // ----- queries -----

    /// Compiles a query in the current scope.
    pub(crate) fn query(&mut self, q: &ast::Query) -> Result<(Op, Columns)> {
        let outermost = self.scopes.len() == 1;
        let mut op = self.group(&q.pattern)?;
        let mut where_vars = scope_vars_group(&q.pattern);
        if outermost {
            for v in &self.params {
                if !where_vars.contains(v) {
                    where_vars.push(v.clone());
                }
            }
        }
        let projection: Option<&Vec<ast::Projection>> = match &q.form {
            Form::Select { projection, .. } => projection.as_ref(),
            _ => None,
        };
        let grouped = !q.group_by.is_empty()
            || projection.is_some_and(|p| {
                p.iter()
                    .any(|x| x.expr.as_ref().is_some_and(Expr::has_aggregate))
            })
            || q.having.iter().any(Expr::has_aggregate)
            || q.order_by.iter().any(|o| o.expr.has_aggregate());
        let mut aggs: Vec<(Slot, Agg)> = Vec::new();
        let mut key_exprs: Vec<(CExpr, Slot)> = Vec::new();
        let mut visible: Vec<Var> = Vec::new();
        if grouped {
            if matches!(
                q.form,
                Form::Select {
                    projection: None,
                    ..
                }
            ) {
                return err(
                    q.position,
                    "SELECT * is not allowed with GROUP BY or aggregates",
                );
            }
            for (e, alias) in &q.group_by {
                let ce = self.expr(e)?;
                let slot = match (alias, e) {
                    (Some(v), _) => {
                        visible.push(v.clone());
                        self.slot(v)
                    }
                    (None, Expr::Var(v)) => {
                        visible.push(v.clone());
                        self.slot(v)
                    }
                    // A key without a name: it groups, but SELECT cannot name it.
                    (None, _) => self.fresh(),
                };
                key_exprs.push((ce, slot));
            }
            where_vars = visible.clone();
        }
        let mut agg_fn = |t: &mut Translator<'s>, a: &ast::Aggregate| -> Result<Slot> {
            let expr = match &a.expr {
                Some(e) => Some(t.expr(e)?),
                None => None,
            };
            let s = t.fresh();
            aggs.push((
                s,
                Agg {
                    func: a.func,
                    distinct: a.distinct,
                    expr,
                    separator: a.separator.clone().unwrap_or_else(|| " ".into()),
                },
            ));
            Ok(s)
        };
        // HAVING, SELECT expressions and ORDER BY, with aggregates replaced by slots.
        let having: Vec<CExpr> = q
            .having
            .iter()
            .map(|h| self.expr_with(h, &mut agg_fn))
            .collect::<Result<_>>()?;
        let mut select_exprs: Vec<(Slot, CExpr, &ast::Projection)> = Vec::new();
        let mut columns: Vec<(Arc<str>, Slot)> = Vec::new();
        let values_vars: Vec<Var> = q
            .values
            .as_ref()
            .map(|v| v.vars.clone())
            .unwrap_or_default();
        let mut scope: HashSet<Var> = where_vars.iter().cloned().collect();
        scope.extend(values_vars.iter().cloned());
        if let Some(items) = projection {
            for item in items {
                match &item.expr {
                    None => {
                        if grouped && !scope.contains(&item.var) {
                            return err(
                                item.position,
                                format!(
                                    "?{} is neither grouped nor an aggregate; with GROUP BY, \
                                     SELECT may only name grouped variables",
                                    item.var
                                ),
                            );
                        }
                        let s = self.slot(&item.var);
                        if !columns.iter().any(|(n, _)| **n == *item.var) {
                            columns.push((item.var.clone(), s));
                        }
                    }
                    Some(e) => {
                        if scope.contains(&item.var) {
                            return err(
                                item.position,
                                format!("?{} is already in scope; choose another name", item.var),
                            );
                        }
                        if grouped {
                            let mut used = Vec::new();
                            e.vars(&mut used);
                            if let Some(v) = used.iter().find(|v| !scope.contains(*v)) {
                                return err(
                                    item.position,
                                    format!("?{v} is used outside an aggregate but not grouped"),
                                );
                            }
                        }
                        let ce = self.expr_with(e, &mut agg_fn)?;
                        let s = self.slot(&item.var);
                        scope.insert(item.var.clone());
                        columns.push((item.var.clone(), s));
                        select_exprs.push((s, ce, item));
                    }
                }
            }
        }
        let order: Vec<(CExpr, bool)> = q
            .order_by
            .iter()
            .map(|o| Ok((self.expr_with(&o.expr, &mut agg_fn)?, o.descending)))
            .collect::<Result<_>>()?;
        if grouped {
            op = Op::Group {
                input: Box::new(op),
                keys: key_exprs,
                aggs,
            };
        }
        if !having.is_empty() {
            op = Op::Filter(having, Box::new(op));
        }
        if let Some(v) = &q.values {
            let t = self.table(v);
            op = join(op, t);
        }
        if !select_exprs.is_empty() {
            op = Op::Extend(
                Box::new(op),
                select_exprs.into_iter().map(|(s, e, _)| (s, e)).collect(),
            );
        }
        if !order.is_empty() {
            op = Op::OrderBy(Box::new(op), order);
        }
        if projection.is_none() && matches!(q.form, Form::Select { .. }) {
            // SELECT *: the visible variables of the pattern (and VALUES), in order of
            // appearance.
            let mut vars = scope_vars_group(&q.pattern);
            if outermost {
                for v in &self.params {
                    if !vars.contains(v) {
                        vars.push(v.clone());
                    }
                }
            }
            for v in values_vars {
                if !vars.contains(&v) {
                    vars.push(v);
                }
            }
            for v in vars {
                if v.starts_with("_:") {
                    continue;
                }
                let s = self.slot(&v);
                columns.push((v, s));
            }
        }
        Ok((op, columns))
    }

    /// A subquery: its own variable scope; only the projected variables are visible outside.
    fn subquery(&mut self, q: &ast::Query) -> Result<Op> {
        self.scopes.push(HashMap::new());
        let result = self.query(q);
        self.scopes.pop();
        let (mut op, columns) = result?;
        let distinct = matches!(
            q.form,
            Form::Select { distinct: true, .. } | Form::Select { reduced: true, .. }
        );
        let mut map = Vec::new();
        for (name, inner_slot) in &columns {
            let outer = self.slot(name);
            map.push((*inner_slot, outer));
        }
        op = Op::Project(Box::new(op), map);
        if distinct {
            op = Op::Distinct(Box::new(op));
        }
        if q.offset > 0 || q.limit.is_some() {
            op = Op::Slice(Box::new(op), q.offset, q.limit);
        }
        Ok(op)
    }

    pub(crate) fn template(&mut self, triples: &[ast::TemplateTriple]) -> Vec<TTriple> {
        triples
            .iter()
            .map(|t| TTriple {
                s: self.tpos(&t.subject),
                p: self.tpos(&t.predicate),
                o: self.tpos(&t.object),
                g: None,
            })
            .collect()
    }

    pub(crate) fn tpos(&mut self, t: &TermPat) -> TPos {
        match t {
            TermPat::Var(v) => TPos::Var(self.slot(v)),
            TermPat::Term(t) => TPos::Const(t.clone()),
            TermPat::Blank(b) => TPos::Blank(b.clone()),
        }
    }
}

/// `a ⋈ b` with the identity removed.
pub(crate) fn join(a: Op, b: Op) -> Op {
    match (a, b) {
        (Op::Unit, b) => b,
        (a, Op::Unit) => a,
        (a, b) => Op::Join(Box::new(a), Box::new(b)),
    }
}

/// Joins a basic graph pattern, merging it into a preceding one.
fn join_bgp(g: Op, atoms: Vec<Atom>) -> Op {
    match g {
        Op::Unit => Op::Bgp(atoms),
        Op::Bgp(mut a) => {
            a.extend(atoms);
            Op::Bgp(a)
        }
        g => join(g, Op::Bgp(atoms)),
    }
}

fn conjunction(mut fs: Vec<CExpr>) -> CExpr {
    let mut e = fs.remove(0);
    for f in fs {
        e = CExpr::And(Box::new(e), Box::new(f));
    }
    e
}

/// The XSD datatype a function IRI casts to.
fn cast_target(iri: &str) -> Option<&'static str> {
    Some(match iri {
        xsd::STRING => xsd::STRING,
        xsd::BOOLEAN => xsd::BOOLEAN,
        xsd::DECIMAL => xsd::DECIMAL,
        xsd::INTEGER => xsd::INTEGER,
        xsd::FLOAT => xsd::FLOAT,
        xsd::DOUBLE => xsd::DOUBLE,
        xsd::DATE_TIME => xsd::DATE_TIME,
        _ => return None,
    })
}

/// The in-scope variables of a group graph pattern (section 18.2.1), in order of first
/// appearance (hidden variables included).
pub(crate) fn scope_vars_group(g: &Group) -> Vec<Var> {
    let mut out: Vec<Var> = Vec::new();
    let add = |v: &Var, out: &mut Vec<Var>| {
        if !out.contains(v) {
            out.push(v.clone());
        }
    };
    match g {
        Group::SubSelect(q) => match &q.form {
            Form::Select {
                projection: Some(items),
                ..
            } => {
                for item in items {
                    add(&item.var, &mut out);
                }
            }
            _ => {
                for v in scope_vars_group(&q.pattern) {
                    add(&v, &mut out);
                }
                if let Some(values) = &q.values {
                    for v in &values.vars {
                        add(v, &mut out);
                    }
                }
            }
        },
        Group::Elems(elems) => {
            for e in elems {
                match e {
                    Elem::Triples(ts) => {
                        for t in ts {
                            if let Some(v) = t.subject.var() {
                                add(v, &mut out);
                            }
                            if let Pred::Var(v) = &t.predicate {
                                add(v, &mut out);
                            }
                            if let Some(v) = t.object.var() {
                                add(v, &mut out);
                            }
                        }
                    }
                    Elem::Optional(p) => {
                        for v in scope_vars_group(p) {
                            add(&v, &mut out);
                        }
                    }
                    Elem::Union(ps) => {
                        for p in ps {
                            for v in scope_vars_group(p) {
                                add(&v, &mut out);
                            }
                        }
                    }
                    Elem::Graph(name, p) => {
                        if let Some(v) = name.var() {
                            add(v, &mut out);
                        }
                        for v in scope_vars_group(p) {
                            add(&v, &mut out);
                        }
                    }
                    Elem::Service { name, group, .. } => {
                        if let Some(v) = name.var() {
                            add(v, &mut out);
                        }
                        for v in scope_vars_group(group) {
                            add(&v, &mut out);
                        }
                    }
                    Elem::Bind(_, v, _) => add(v, &mut out),
                    Elem::Values(values) => {
                        for v in &values.vars {
                            add(v, &mut out);
                        }
                    }
                    Elem::Filter(_) | Elem::Minus(_) => {}
                }
            }
        }
    }
    out
}

/// Compiles a query with translator `t` (which may hold an initial solution).
pub(crate) fn compile_with(mut t: Translator<'_>, q: &ast::Query) -> Result<Plan> {
    let (mut op, columns) = t.query(q)?;
    let output = match &q.form {
        Form::Select { .. } => Output::Select(columns.clone()),
        Form::Ask => Output::Ask,
        Form::Construct(template) => Output::Construct(t.template(template)),
        Form::Describe(targets) => Output::Describe(match targets {
            Some(ts) => ts.iter().map(|x| t.tpos(x)).collect(),
            None => scope_vars_group(&q.pattern)
                .iter()
                .filter(|v| !v.starts_with("_:"))
                .map(|v| TPos::Var(t.slot(v)))
                .collect(),
        }),
    };
    if let Form::Select {
        distinct, reduced, ..
    } = q.form
    {
        op = Op::Project(
            Box::new(op),
            columns.iter().map(|(_, s)| (*s, *s)).collect(),
        );
        if distinct || reduced {
            op = Op::Distinct(Box::new(op));
        }
    }
    if q.offset > 0 || q.limit.is_some() {
        op = Op::Slice(Box::new(op), q.offset, q.limit);
    }
    let dataset = q.dataset.as_ref().map(|d| DatasetSpec {
        default: Some(d.default.iter().map(|i| i.as_arc().clone()).collect()),
        named: Some(d.named.iter().map(|i| i.as_arc().clone()).collect()),
    });
    Ok(Plan {
        op,
        slots: t.names.len(),
        output,
        dataset,
    })
}
