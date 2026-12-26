//! Translation of the abstract syntax into the SPARQL algebra (section 18.2), with variables
//! numbered as slots of a solution and the syntactic checks of scope and grouping.
//!
//! The functions that recurse along the nesting of a query (at most `parser::MAX_NESTING` levels)
//! do little themselves, so that their stack frames stay small.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Boxed as Result;
use super::ast::{
    self, AggFunc, ArithOp, Builtin, CmpOp, Elem, Expr, Form, Group, Path, Pred, TermPat, Var,
};
use super::store::{Store, Tid, UNBOUND};
use crate::error::Error;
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
    Or(Vec<CExpr>),
    And(Vec<CExpr>),
    Not(Box<CExpr>),
    Cmp(CmpOp, Box<CExpr>, Box<CExpr>),
    In(Box<CExpr>, Vec<CExpr>, bool),
    /// From left to right.
    Arith(Box<CExpr>, Vec<(ArithOp, CExpr)>),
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
    /// An operator and the steps that change its solutions one after the other: a group graph
    /// pattern is one list, however many elements it has.
    Steps(Box<Op>, Vec<Step>),
    Filter(Vec<CExpr>, Box<Op>),
    Union(Vec<Op>),
    Graph(PTerm, Box<Op>),
    Table(Vec<Slot>, Vec<Vec<Tid>>),
    /// `SERVICE`: evaluation fails with this message unless `SILENT` (then it is `Unit`).
    Service(bool, String),
    /// Groups by the values of `keys` (an expression to group by is assigned to its slot
    /// before).
    Group {
        input: Box<Op>,
        keys: Vec<Slot>,
        aggs: Vec<(Slot, Agg)>,
    },
    OrderBy(Box<Op>, Vec<(CExpr, bool)>),
    /// Keeps the `from` slots (copied to `to`) and clears every other slot.
    Project(Box<Op>, Vec<(Slot, Slot)>),
    Distinct(Box<Op>),
    Slice(Box<Op>, u64, Option<u64>),
}

/// What one element of a group graph pattern does to the solutions of the elements before it.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    Join(Op),
    /// `OPTIONAL`, with the filters of its group.
    LeftJoin(Op, Option<CExpr>),
    Minus(Op),
    /// Assigns the expressions to their slots in order, in each solution.
    Extend(Vec<(Slot, CExpr)>),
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
    Err(Box::new(Error::QuerySyntax {
        message: message.into(),
        position,
    }))
}

/// Compiles an aggregate and returns the slot that will hold its value.
type OnAggregate<'a, 's> = &'a mut dyn FnMut(&mut Translator<'s>, &ast::Aggregate) -> Result<Slot>;

/// A group graph pattern on its way: the elements translated so far.
struct Partial {
    op: Op,
    filters: Vec<CExpr>,
    in_scope: HashSet<Var>,
}

impl Partial {
    fn then(&mut self, step: Step) {
        let op = std::mem::replace(&mut self.op, Op::Unit);
        self.op = then(op, step);
    }

    fn join(&mut self, b: Op) {
        let op = std::mem::replace(&mut self.op, Op::Unit);
        self.op = join(op, b);
    }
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
        let (op, vars) = start.unwrap_or((Op::Unit, Vec::new()));
        let mut g = Partial {
            op,
            filters: Vec::new(),
            in_scope: vars.into_iter().collect(),
        };
        for e in elems {
            self.element(e, &mut g)?;
        }
        Ok(if g.filters.is_empty() {
            g.op
        } else {
            Op::Filter(g.filters, Box::new(g.op))
        })
    }

    fn element(&mut self, e: &Elem, g: &mut Partial) -> Result<()> {
        match e {
            Elem::Triples(ts) => self.triples(ts, g),
            Elem::Filter(f) => {
                let f = self.expr(f)?;
                g.filters.push(f);
            }
            Elem::Optional(p) => {
                g.in_scope.extend(scope_vars_group(p));
                let step = match self.group(p)? {
                    Op::Filter(fs, inner) => Step::LeftJoin(*inner, Some(CExpr::And(fs))),
                    a => Step::LeftJoin(a, None),
                };
                g.then(step);
            }
            Elem::Minus(p) => {
                let a = self.group(p)?;
                g.then(Step::Minus(a));
            }
            Elem::Union(groups) => {
                let u = self.union(groups, &mut g.in_scope)?;
                g.join(u);
            }
            Elem::Graph(name, p) => {
                g.in_scope.extend(name.var().cloned());
                g.in_scope.extend(scope_vars_group(p));
                let name = self.pterm(name);
                let inner = Box::new(self.group(p)?);
                g.join(Op::Graph(name, inner));
            }
            Elem::Service { silent, name, .. } => g.join(service(*silent, name)),
            Elem::Bind(expr, v, at) => self.bind(expr, v, *at, g)?,
            Elem::Values(values) => {
                g.in_scope.extend(values.vars.iter().cloned());
                let t = self.table(values);
                g.join(t);
            }
        }
        Ok(())
    }

    fn triples(&mut self, ts: &[ast::TriplePattern], g: &mut Partial) {
        for t in ts {
            for v in [&t.subject, &t.object].into_iter().filter_map(TermPat::var) {
                g.in_scope.insert(v.clone());
            }
            if let Pred::Var(v) = &t.predicate {
                g.in_scope.insert(v.clone());
            }
        }
        let (bgp, extra) = self.bgp(ts);
        g.op = join_bgp(std::mem::replace(&mut g.op, Op::Unit), bgp);
        for x in extra {
            g.join(x);
        }
    }

    fn union(&mut self, groups: &[Group], in_scope: &mut HashSet<Var>) -> Result<Op> {
        for p in groups {
            in_scope.extend(scope_vars_group(p));
        }
        let mut ops = Vec::with_capacity(groups.len());
        for p in groups {
            ops.push(self.group(p)?);
        }
        Ok(if ops.len() == 1 {
            ops.pop().expect("one group")
        } else {
            Op::Union(ops)
        })
    }

    fn bind(&mut self, expr: &Expr, v: &Var, at: usize, g: &mut Partial) -> Result<()> {
        if g.in_scope.contains(v) {
            return err(
                at,
                format!("BIND assigns ?{v}, which is already in scope in its group"),
            );
        }
        let e = self.expr(expr)?;
        let s = self.slot(v);
        g.in_scope.insert(v.clone());
        g.then(Step::Extend(vec![(s, e)]));
        Ok(())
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
    fn bgp(&mut self, ts: &[ast::TriplePattern]) -> (Vec<Atom>, Vec<Op>) {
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
                Pred::Path(path) => self.path_atoms(s, path, o, &mut atoms, &mut extra),
            }
        }
        (atoms, extra)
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
    ) {
        match path {
            Path::Iri(i) => {
                let p = PTerm::Const(self.store.intern(&Term::Iri(i.clone())));
                atoms.push(Atom::Triple(TriplePat { s, p, o }));
            }
            Path::Inverse(inner) => self.path_atoms(o, inner, s, atoms, extra),
            Path::Sequence(items) => {
                let mut from = s;
                for (k, item) in items.iter().enumerate() {
                    let to = if k + 1 == items.len() {
                        o
                    } else {
                        PTerm::Var(self.fresh())
                    };
                    self.path_atoms(from, item, to, atoms, extra);
                    from = to;
                }
            }
            Path::Alternative(items) => {
                let mut branches = Vec::with_capacity(items.len());
                for item in items {
                    let (mut a, mut x) = (Vec::new(), Vec::new());
                    self.path_atoms(s, item, o, &mut a, &mut x);
                    branches.push(x.into_iter().fold(Op::Bgp(a), join));
                }
                extra.push(Op::Union(branches));
            }
            _ => {
                let p = self.path_op(path);
                atoms.push(Atom::Path(s, p, o));
            }
        }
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
            err(
                0,
                "aggregates are only allowed in SELECT, HAVING and ORDER BY",
            )
        })
    }

    /// Compiles `e`; `agg` compiles an aggregate (in order of appearance) and returns the
    /// slot that holds its value.
    fn expr_with(&mut self, e: &Expr, agg: OnAggregate<'_, 's>) -> Result<CExpr> {
        match e {
            Expr::Var(v) => Ok(CExpr::Var(self.slot(v))),
            Expr::Term(t) => Ok(CExpr::Const(self.store.intern(t))),
            Expr::Bound(v) => Ok(CExpr::Bound(self.slot(v))),
            Expr::Not(a) => self.boxed(a, agg).map(CExpr::Not),
            Expr::Neg(a) => self.boxed(a, agg).map(CExpr::Neg),
            Expr::Plus(a) => self.boxed(a, agg).map(CExpr::Plus),
            Expr::Or(args) => self.exprs(args, agg).map(CExpr::Or),
            Expr::And(args) => self.exprs(args, agg).map(CExpr::And),
            Expr::Builtin(b, args) => self.exprs(args, agg).map(|args| CExpr::Builtin(*b, args)),
            Expr::Cmp(op, a, b) => {
                let a = self.boxed(a, agg)?;
                self.boxed(b, agg).map(|b| CExpr::Cmp(*op, a, b))
            }
            Expr::In(a, list, not) => {
                let a = self.boxed(a, agg)?;
                self.exprs(list, agg).map(|list| CExpr::In(a, list, *not))
            }
            Expr::Arith(a, rest) => {
                let a = self.boxed(a, agg)?;
                self.terms(rest, agg).map(|rest| CExpr::Arith(a, rest))
            }
            Expr::Function(iri, args) => match (cast_target(iri.as_str()), &args[..]) {
                (Some(dt), [a]) => self.boxed(a, agg).map(|a| CExpr::Cast(dt, a)),
                _ => Ok(CExpr::Unknown),
            },
            Expr::Exists(g, not) => self.group(g).map(|op| CExpr::Exists(Box::new(op), *not)),
            Expr::Aggregate(a) => agg(self, a).map(CExpr::Var),
        }
    }

    fn boxed(&mut self, e: &Expr, agg: OnAggregate<'_, 's>) -> Result<Box<CExpr>> {
        self.expr_with(e, agg).map(Box::new)
    }

    fn exprs(&mut self, es: &[Expr], agg: OnAggregate<'_, 's>) -> Result<Vec<CExpr>> {
        let mut out = Vec::with_capacity(es.len());
        for e in es {
            out.push(self.expr_with(e, agg)?);
        }
        Ok(out)
    }

    /// The operands of a chain of arithmetic operators after the first one.
    fn terms(
        &mut self,
        rest: &[(ArithOp, Expr)],
        agg: OnAggregate<'_, 's>,
    ) -> Result<Vec<(ArithOp, CExpr)>> {
        let mut out = Vec::with_capacity(rest.len());
        for (op, e) in rest {
            out.push((*op, self.expr_with(e, agg)?));
        }
        Ok(out)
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
        let mut keys: Vec<Slot> = Vec::new();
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
            // "GROUP BY (?x + ?y AS ?z) ... is equivalent to { ... BIND (?x + ?y AS ?z) } GROUP BY
            // ?z" (section 11.2): later keys and the aggregates see ?z.
            let mut assigned = Vec::new();
            for (e, alias) in &q.group_by {
                let named = match (alias, e) {
                    (Some(v), _) | (None, Expr::Var(v)) => Some(v),
                    // A key without a name: it groups, but SELECT cannot name it.
                    (None, _) => None,
                };
                let value = match (alias, e) {
                    (None, Expr::Var(_)) => None,
                    _ => Some(self.expr(e)?),
                };
                let slot = match named {
                    Some(v) => {
                        visible.push(v.clone());
                        self.slot(v)
                    }
                    None => self.fresh(),
                };
                assigned.extend(value.map(|e| (slot, e)));
                keys.push(slot);
            }
            if !assigned.is_empty() {
                op = then(op, Step::Extend(assigned));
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
                keys,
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
            let items = select_exprs.into_iter().map(|(s, e, _)| (s, e)).collect();
            op = then(op, Step::Extend(items));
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

/// `SERVICE`, which this engine refuses.
fn service(silent: bool, name: &TermPat) -> Op {
    let what = match name {
        TermPat::Term(t) => t.to_string(),
        TermPat::Var(v) => format!("?{v}"),
        TermPat::Blank(b) => format!("_:{b}"),
    };
    Op::Service(
        silent,
        format!("SERVICE {what} is not supported (federated queries need a network)"),
    )
}

/// `op`, then `step`.
fn then(op: Op, step: Step) -> Op {
    match (op, step) {
        (Op::Steps(first, mut steps), step) => {
            match (steps.last_mut(), step) {
                (Some(Step::Extend(items)), Step::Extend(more)) => items.extend(more),
                (_, step) => steps.push(step),
            }
            Op::Steps(first, steps)
        }
        (op, step) => Op::Steps(Box::new(op), vec![step]),
    }
}

/// `a ⋈ b` with the identity removed.
fn join(a: Op, b: Op) -> Op {
    match (a, b) {
        (Op::Unit, b) => b,
        (a, Op::Unit) => a,
        (a, b) => then(a, Step::Join(b)),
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
