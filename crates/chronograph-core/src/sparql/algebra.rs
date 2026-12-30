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
use super::constants::Constants;
use super::service::{Call, Inside};
use super::store::{Store, Tid, UNBOUND};
use crate::error::Error;
use crate::rdf::{Term, xsd};

/// A variable's position in a solution.
pub(crate) type Slot = usize;

/// The projected variables of a query (or those `DESCRIBE *` stands for) and their slots.
pub(crate) type Columns = Vec<(Arc<str>, Slot)>;

/// Expressions and the slots they are assigned to, in order.
type Assigned = Vec<(Slot, CExpr)>;

/// A position of a triple pattern: a variable or a term.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// The hidden variable stands for the triple term with these parts. It is a position of
    /// another atom or a part of another triple term, which binds it if its parts do not. The flag
    /// tells that it is the object of a triple pattern, so that only objects of the data match.
    Term(Slot, [PTerm; 3], bool),
}

/// What an [`Atom::Term`] consists of.
pub(crate) type TermParts = (Slot, [PTerm; 3], bool);

impl Atom {
    /// The positions of the atom that have a value in a solution.
    pub(crate) fn terms(&self) -> impl Iterator<Item = PTerm> + use<> {
        let terms = match *self {
            Atom::Triple(TriplePat { s, p, o }) => [Some(s), Some(p), Some(o), None],
            Atom::Path(s, _, o) => [Some(s), Some(o), None, None],
            Atom::Term(t, [s, p, o], _) => [Some(PTerm::Var(t)), Some(s), Some(p), Some(o)],
        };
        terms.into_iter().flatten()
    }
}

/// The triple terms with variables of one basic graph pattern: the hidden variable of each and its
/// parts. The same triple term has one variable, and one inside another comes before it.
#[derive(Default)]
struct TripleTerms {
    list: Vec<(Slot, [PTerm; 3])>,
    index: HashMap<[PTerm; 3], Slot>,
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
    /// `IN`, or `NOT IN` if the flag is set.
    In(Box<CExpr>, Vec<Member>, bool),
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
    Exists(Box<Exists>),
}

/// A part of the list of an `IN`.
#[derive(Clone, Debug)]
pub(crate) enum Member {
    /// An item that is not a constant.
    Expr(CExpr),
    /// All the constants up to the next other item. (The items are evaluated in their order: one can end
    /// the query with an error, or change the values of `RAND()` after it.)
    Constants(Box<Constants>),
}

/// `EXISTS`, or `NOT EXISTS` if `negated`.
#[derive(Clone, Debug)]
pub(crate) struct Exists {
    pub(crate) pattern: Op,
    pub(crate) negated: bool,
    /// The variables of the subqueries in the pattern, each after the variable of the same name
    /// in the scope around it: the solution `EXISTS` is evaluated for gives both one value.
    pub(crate) same: Vec<(Slot, Slot)>,
    /// The triple terms of the patterns that have one at an end of a path, as in [`Atom::Term`], each after
    /// those inside it. If the solution gives all parts of one a value, it is a constant, and a path of
    /// length zero leads from it to itself even if the graph does not have it.
    pub(crate) terms: Vec<TermParts>,
    /// Whether the pattern is [`stateful`].
    pub(crate) stateful: bool,
}

/// What the solution of an `EXISTS` puts into its pattern beside the values of the variables that have the
/// names of those outside: see [`Exists`], but `same` is in the reverse order.
#[derive(Default)]
struct Given {
    same: Vec<(Slot, Slot)>,
    terms: Vec<TermParts>,
}

/// An aggregate of a group.
#[derive(Clone, Debug)]
pub(crate) struct Agg {
    pub(crate) func: AggFunc,
    pub(crate) distinct: bool,
    pub(crate) over: Over,
    pub(crate) separator: String,
}

/// What an aggregate is computed over.
#[derive(Clone, Debug)]
pub(crate) enum Over {
    Values(CExpr),
    /// `*`: the solutions, which are different if one of these variables is.
    Solutions(Vec<Slot>),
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
    /// `SERVICE`, also as all that an `OPTIONAL` has.
    Service(Box<Call>),
}

/// Whether the evaluation of an operator calls a function whose value depends on the calls before
/// it: `RAND`, `UUID`, `STRUUID` or `BNODE`.
pub(crate) fn stateful(op: &Op) -> bool {
    match op {
        Op::Unit | Op::Bgp(_) | Op::Table(..) => false,
        Op::Steps(first, steps) => {
            stateful(first)
                || steps.iter().any(|step| match step {
                    Step::Join(b) | Step::Minus(b) => stateful(b),
                    Step::LeftJoin(b, f) => stateful(b) || f.as_ref().is_some_and(CExpr::stateful),
                    Step::Extend(items) => items.iter().any(|(_, e)| e.stateful()),
                    Step::Service(call) => call.condition.as_ref().is_some_and(CExpr::stateful),
                })
        }
        Op::Filter(fs, a) => fs.iter().any(CExpr::stateful) || stateful(a),
        Op::Union(ops) => ops.iter().any(stateful),
        Op::Group { input, aggs, .. } => {
            let of = |agg: &Agg| matches!(&agg.over, Over::Values(e) if e.stateful());
            aggs.iter().any(|(_, agg)| of(agg)) || stateful(input)
        }
        Op::OrderBy(a, conds) => conds.iter().any(|(e, _)| e.stateful()) || stateful(a),
        Op::Graph(_, a) | Op::Project(a, _) | Op::Distinct(a) | Op::Slice(a, ..) => stateful(a),
    }
}

impl CExpr {
    fn stateful(&self) -> bool {
        match self {
            CExpr::Var(_) | CExpr::Const(_) | CExpr::Bound(_) | CExpr::Unknown => false,
            CExpr::Builtin(f, args) => {
                matches!(
                    f,
                    Builtin::Rand | Builtin::Uuid | Builtin::StrUuid | Builtin::Bnode
                ) || args.iter().any(CExpr::stateful)
            }
            CExpr::Or(es) | CExpr::And(es) => es.iter().any(CExpr::stateful),
            CExpr::Not(e) | CExpr::Neg(e) | CExpr::Plus(e) | CExpr::Cast(_, e) => e.stateful(),
            CExpr::Cmp(_, a, b) => a.stateful() || b.stateful(),
            CExpr::In(e, list, _) => {
                let member = |m: &Member| matches!(m, Member::Expr(e) if e.stateful());
                e.stateful() || list.iter().any(member)
            }
            CExpr::Arith(e, rest) => e.stateful() || rest.iter().any(|(_, e)| e.stateful()),
            CExpr::Exists(e) => e.stateful,
        }
    }
}

/// A position of a template triple, compiled.
#[derive(Clone, Debug)]
pub(crate) enum TPos {
    Var(Slot),
    Const(Term),
    Blank(Arc<str>),
    /// The triple term of these parts.
    Triple(Box<[TPos; 3]>),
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
    /// The names of the variables, by slot; `_:%` and a number for those that the text does not name.
    pub(crate) names: Vec<Arc<str>>,
    pub(crate) output: Output,
    /// See [`Translator::refused`].
    pub(crate) refused: Option<String>,
    /// See [`Translator::unasked`].
    pub(crate) unasked: Vec<TermPat>,
}

fn err<T>(position: usize, message: impl Into<String>) -> Result<T> {
    Err(Box::new(Error::QuerySyntax {
        message: message.into(),
        position,
    }))
}

/// What an expression reads besides constants: a variable, or the value of an aggregate.
#[derive(Clone, Copy)]
enum Name<'a> {
    Var(&'a Var),
    Aggregate(&'a ast::Aggregate),
}

/// Gives the slot that holds what a name stands for in some clause of a query.
type Names<'a, 's> = &'a mut dyn FnMut(&mut Translator<'s>, Name<'_>) -> Result<Slot>;

/// A group graph pattern on its way: the elements translated so far.
struct Partial {
    op: Op,
    filters: Vec<CExpr>,
    /// The variables of the initial solution, which `BIND` may not assign either.
    given: HashSet<Var>,
    scope: Scope,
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

/// A query level after its pattern: the names its clauses may use (sections 11.4 and 18.2.4).
struct Level {
    grouped: bool,
    /// The variables in scope in the pattern, in order of appearance: what `*` stands for,
    /// without the hidden variables of blank nodes and paths.
    input: Vec<Var>,
    /// The same as a set. `GROUP BY` may not assign to them, and `SELECT` neither, unless grouping
    /// hides them and the expression has no aggregate.
    pattern: HashSet<Var>,
    /// After grouping, the only variables that expressions may name outside aggregates: the
    /// grouped ones, then those of `VALUES` and the names `SELECT` assigns.
    visible: HashSet<Var>,
    aggs: Vec<(Slot, Agg)>,
}

impl Level {
    fn hides(&self, v: &Var) -> bool {
        self.grouped && !self.visible.contains(v)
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
    /// Of the enclosing `EXISTS`.
    exists: Vec<Given>,
    /// Why the query cannot run, whatever the data is: it has a `SERVICE` without `SILENT`.
    pub(crate) refused: Option<String>,
    /// Whether somebody answers `SERVICE`.
    pub(crate) services: bool,
    /// The names of the `SERVICE SILENT` that nobody answers. There is nothing to do for them.
    pub(crate) unasked: Vec<TermPat>,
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
            exists: Vec::new(),
            refused: None,
            services: false,
            unasked: Vec::new(),
        }
    }

    /// Makes `bindings` the initial solution of the outermost group pattern.
    pub(crate) fn set_initial(&mut self, bindings: &[(Var, Term)]) {
        if bindings.is_empty() {
            return;
        }
        for (_, t) in bindings {
            self.store.reserve(t);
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

    /// The name of a graph.
    fn name(&mut self, t: &TermPat) -> PTerm {
        self.pterm(t, &mut TripleTerms::default())
            .expect("a variable or an IRI")
    }

    /// A position of a triple pattern; its triple terms with variables are added to `terms`. `None`
    /// if no term matches it, because it is a triple term whose subject is a literal or a triple
    /// term.
    fn pterm(&mut self, t: &TermPat, terms: &mut TripleTerms) -> Option<PTerm> {
        Some(match t {
            TermPat::Var(v) => PTerm::Var(self.slot(v)),
            TermPat::Term(t) => PTerm::Const(self.store.intern(t)),
            TermPat::Blank(_) => unreachable!("graph patterns have no template blank nodes"),
            TermPat::Triple(t) => {
                match &t.subject {
                    TermPat::Var(_) => {}
                    TermPat::Term(s) if s.is_resource() => {}
                    _ => return None,
                }
                let parts = [
                    self.pterm(&t.subject, terms)?,
                    self.pterm(&t.predicate, terms)?,
                    self.pterm(&t.object, terms)?,
                ];
                PTerm::Var(match terms.index.get(&parts) {
                    Some(&slot) => slot,
                    None => {
                        let slot = self.fresh();
                        terms.index.insert(parts, slot);
                        terms.list.push((slot, parts));
                        slot
                    }
                })
            }
        })
    }

    // ----- graph patterns -----

    pub(crate) fn group(&mut self, g: &Group) -> Result<Op> {
        self.scoped_group(g).map(|(op, _)| op)
    }

    /// The pattern of a group and the variables in scope in it.
    fn scoped_group(&mut self, g: &Group) -> Result<(Op, Scope)> {
        let (op, filters, scope) = self.parts(g)?;
        let op = if filters.is_empty() {
            op
        } else {
            Op::Filter(filters, Box::new(op))
        };
        Ok((op, scope))
    }

    /// The pattern of a group, the filters that stand in the group itself, not in a group inside, and
    /// the variables in scope in it.
    fn parts(&mut self, g: &Group) -> Result<(Op, Vec<CExpr>, Scope)> {
        let start = self.initial.take();
        match g {
            Group::SubSelect(q) => {
                let (sub, scope) = self.subquery(q)?;
                let op = match start {
                    Some((t, _)) => join(t, sub),
                    None => sub,
                };
                Ok((op, Vec::new(), scope))
            }
            Group::Elems(elems) => self.elems(elems, start),
        }
    }

    fn elems(
        &mut self,
        elems: &[Elem],
        start: Option<(Op, Vec<Var>)>,
    ) -> Result<(Op, Vec<CExpr>, Scope)> {
        let (op, vars) = start.unwrap_or((Op::Unit, Vec::new()));
        let mut g = Partial {
            op,
            filters: Vec::new(),
            given: vars.into_iter().collect(),
            scope: Scope::default(),
        };
        for e in elems {
            self.element(e, &mut g)?;
        }
        Ok((g.op, g.filters, g.scope))
    }

    /// Adds an element. This is on the stack once for each level of nesting, so whatever an element needs
    /// is in a function of its own.
    fn element(&mut self, e: &Elem, g: &mut Partial) -> Result<()> {
        match e {
            Elem::Triples(ts) => self.triples(ts, g),
            Elem::Filter(f) => self.expr(f).map(|f| g.filters.push(f)),
            Elem::Optional(p) => self.optional(p, g),
            Elem::Minus(p) => self.scoped_group(p).map(|(a, _)| g.then(Step::Minus(a))),
            Elem::Union(groups) => self.union(groups, g),
            Elem::Graph(name, p) => self.graph(name, p, g),
            Elem::Service {
                silent,
                name,
                group,
                prologue,
                text,
            } => self.service(*silent, name, group, [prologue, text], g),
            Elem::Bind(expr, v, at) => self.bind(expr, v, *at, g),
            Elem::Values(values) => self.values(values, g),
        }
    }

    fn triples(&mut self, ts: &[ast::TriplePattern], g: &mut Partial) -> Result<()> {
        for t in ts {
            t.each_var(&mut |v| g.scope.add(v));
        }
        let Some((bgp, extra)) = self.bgp(ts) else {
            g.join(Op::Table(Vec::new(), Vec::new()));
            return Ok(());
        };
        g.op = join_bgp(std::mem::replace(&mut g.op, Op::Unit), bgp);
        for x in extra {
            g.join(x);
        }
        Ok(())
    }

    fn optional(&mut self, p: &Group, g: &mut Partial) -> Result<()> {
        // Only the filters of the group itself see the solutions before it (section 18.2.2.6).
        let (a, filters, scope) = self.parts(p)?;
        g.scope.append(scope);
        let condition = (!filters.is_empty()).then_some(CExpr::And(filters));
        g.then(left_join(a, condition));
        Ok(())
    }

    fn graph(&mut self, name: &TermPat, p: &Group, g: &mut Partial) -> Result<()> {
        g.scope.extend(name.var());
        let name = self.name(name);
        let (inner, scope) = self.scoped_group(p)?;
        g.scope.append(scope);
        g.join(Op::Graph(name, Box::new(inner)));
        Ok(())
    }

    fn values(&mut self, values: &ast::Values, g: &mut Partial) -> Result<()> {
        g.scope.extend(&values.vars);
        let t = self.table(values);
        g.join(t);
        Ok(())
    }

    /// `SERVICE`. If nobody answers it, `SILENT` makes it one solution that binds nothing.
    fn service(
        &mut self,
        silent: bool,
        name: &TermPat,
        group: &Group,
        [prologue, text]: [&str; 2],
        g: &mut Partial,
    ) -> Result<()> {
        // The service gets the text of the group. What is wrong with it does not depend on the answer.
        let mut own = Translator::new(self.store);
        own.services = true;
        own.open();
        own.group(group)?;
        let names = own.scopes.pop().expect("a scope").into_keys();
        if !self.services && !silent {
            self.refuse(name);
            return Ok(());
        }
        let mut vars = scope_vars_group(group);
        g.scope.extend(name.var());
        g.scope.extend(&vars);
        if self.services {
            vars.retain(|v| !v.starts_with("_:"));
            let vars = vars.into_iter().map(|v| (v.clone(), self.slot(&v)));
            let vars = vars.collect();
            let mut call = Call::new(self.name(name), silent, vars, prologue, text);
            if !self.exists.is_empty() {
                let mut names: Vec<Var> = names.filter(|v| !v.starts_with("_:")).collect();
                names.sort_unstable();
                let names = names.into_iter().map(|v| (v.clone(), self.slot(&v)));
                call.inside = Some(Box::new(Inside {
                    group: group.clone(),
                    names: names.collect(),
                }));
            }
            g.then(Step::Service(Box::new(call)));
        } else {
            self.unasked.push(name.clone());
        }
        Ok(())
    }

    /// Records that the query calls a service that nobody answers.
    fn refuse(&mut self, service: &TermPat) {
        let service = match service {
            TermPat::Term(t) => t.to_string(),
            TermPat::Var(v) => format!("?{v}"),
            other => unreachable!("a service is a variable or an IRI, not {other:?}"),
        };
        self.refused.get_or_insert_with(|| {
            format!(
                "SERVICE {service} is not supported here: Chronograph opens no connection (queries and \
                 updates take a function that asks the service)"
            )
        });
    }

    fn union(&mut self, groups: &[Group], g: &mut Partial) -> Result<()> {
        let mut ops = Vec::with_capacity(groups.len());
        for p in groups {
            let (op, vars) = self.scoped_group(p)?;
            g.scope.append(vars);
            ops.push(op);
        }
        g.join(if ops.len() == 1 {
            ops.pop().expect("one group")
        } else {
            Op::Union(ops)
        });
        Ok(())
    }

    fn bind(&mut self, expr: &Expr, v: &Var, at: usize, g: &mut Partial) -> Result<()> {
        if g.scope.known.contains(v) || g.given.contains(v) {
            return err(
                at,
                format!("BIND assigns ?{v}, which is already in scope in its group"),
            );
        }
        let e = self.expr(expr)?;
        let s = self.slot(v);
        g.scope.add(v);
        g.then(Step::Extend(vec![(s, e)]));
        Ok(())
    }

    pub(crate) fn table(&mut self, values: &ast::Values) -> Op {
        let slots: Vec<Slot> = values.vars.iter().map(|v| self.slot(v)).collect();
        let rows = values
            .rows
            .iter()
            .map(|row| {
                self.store.tick();
                row.iter()
                    .map(|t| t.as_ref().map_or(UNBOUND, |t| self.store.intern(t)))
                    .collect()
            })
            .collect();
        Op::Table(slots, rows)
    }

    /// A basic graph pattern with paths: triples, native paths and triple terms, plus the unions that
    /// alternatives translate to (to be joined in this order). `None` if nothing can match it.
    fn bgp(&mut self, ts: &[ast::TriplePattern]) -> Option<(Vec<Atom>, Vec<Op>)> {
        let mut atoms = Vec::new();
        let mut extra = Vec::new();
        let mut terms = TripleTerms::default();
        for t in ts {
            self.store.tick();
            let s = self.pterm(&t.subject, &mut terms)?;
            let o = self.pterm(&t.object, &mut terms)?;
            // "A triple pattern that has another triple pattern in its subject position will fail
            // to match on any RDF graph" (section 18.1.3 of SPARQL 1.2); a path may be empty.
            if matches!(t.subject, TermPat::Triple(_))
                && matches!(t.predicate, Pred::Var(_) | Pred::Path(Path::Iri(_)))
            {
                return None;
            }
            match &t.predicate {
                Pred::Var(v) => {
                    let p = PTerm::Var(self.slot(v));
                    atoms.push(Atom::Triple(TriplePat { s, p, o }));
                }
                Pred::Path(path) => self.path_atoms(s, path, o, &mut atoms, &mut extra),
            }
        }
        // A triple term is matched together with the atoms, unless only a union binds it.
        let mut bound: HashSet<PTerm> = HashSet::new();
        let mut objects: HashSet<PTerm> = HashSet::new();
        if !terms.list.is_empty() {
            bound.extend(atoms.iter().flat_map(Atom::terms));
            objects.extend(atoms.iter().filter_map(|a| match a {
                Atom::Triple(t) => Some(t.o),
                _ => None,
            }));
        }
        let has_term_at_path = |t: &ast::TriplePattern| {
            let is_path = matches!(&t.predicate, Pred::Path(p) if !matches!(p, Path::Iri(_)));
            let ends = [&t.subject, &t.object];
            is_path && ends.iter().any(|t| matches!(t, TermPat::Triple(_)))
        };
        if let Some(given) = self.exists.last_mut()
            && ts.iter().any(has_term_at_path)
        {
            let list = terms.list.iter();
            let flagged =
                list.map(|&(slot, parts)| (slot, parts, objects.contains(&PTerm::Var(slot))));
            given.terms.extend(flagged);
        }
        let mut late = Vec::new();
        for (slot, parts) in terms.list.into_iter().rev() {
            let atom = Atom::Term(slot, parts, objects.contains(&PTerm::Var(slot)));
            if bound.contains(&PTerm::Var(slot)) {
                bound.extend(parts);
                atoms.push(atom);
            } else {
                late.push(atom);
            }
        }
        if !late.is_empty() {
            extra.push(Op::Bgp(late));
        }
        Some((atoms, extra))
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

    /// Compiles an expression of a pattern, which has no aggregates.
    pub(crate) fn expr(&mut self, e: &Expr) -> Result<CExpr> {
        self.expr_with(e, &mut |t, name| match name {
            Name::Var(v) => Ok(t.slot(v)),
            Name::Aggregate(_) => err(
                0,
                "aggregates are only allowed in SELECT, HAVING and ORDER BY",
            ),
        })
    }

    /// Compiles `e`; `names` gives the slots of its variables and aggregates (in order of
    /// appearance), except inside `EXISTS`, whose pattern has the variables of the scope.
    fn expr_with(&mut self, e: &Expr, names: Names<'_, 's>) -> Result<CExpr> {
        match e {
            Expr::Var(v) => names(self, Name::Var(v)).map(CExpr::Var),
            Expr::Term(t) => Ok(CExpr::Const(self.store.intern(t))),
            Expr::Bound(v) => names(self, Name::Var(v)).map(CExpr::Bound),
            Expr::Not(a) => self.boxed(a, names).map(CExpr::Not),
            Expr::Neg(a) => self.boxed(a, names).map(CExpr::Neg),
            Expr::Plus(a) => self.boxed(a, names).map(CExpr::Plus),
            Expr::Or(args) => self.exprs(args, names).map(CExpr::Or),
            Expr::And(args) => self.exprs(args, names).map(CExpr::And),
            Expr::Builtin(b, args) => self.exprs(args, names).map(|a| CExpr::Builtin(*b, a)),
            Expr::Cmp(op, a, b) => {
                let a = self.boxed(a, names)?;
                self.boxed(b, names).map(|b| CExpr::Cmp(*op, a, b))
            }
            Expr::In(a, list, not) => {
                let a = self.boxed(a, names)?;
                self.members(list, names)
                    .map(|list| CExpr::In(a, list, *not))
            }
            Expr::Arith(a, rest) => {
                let a = self.boxed(a, names)?;
                self.terms(rest, names).map(|rest| CExpr::Arith(a, rest))
            }
            Expr::Function(iri, args) => match (cast_target(iri.as_str()), &args[..]) {
                (Some(dt), [a]) => self.boxed(a, names).map(|a| CExpr::Cast(dt, a)),
                _ => {
                    for arg in args {
                        self.expr_with(arg, names)?;
                    }
                    Ok(CExpr::Unknown)
                }
            },
            Expr::Exists(g, not) => self.exists(g, *not),
            Expr::Aggregate(a) => names(self, Name::Aggregate(a)).map(CExpr::Var),
        }
    }

    fn exists(&mut self, g: &Group, negated: bool) -> Result<CExpr> {
        self.exists.push(Given::default());
        let pattern = self.scoped_group(g);
        let Given { mut same, terms } = self.exists.pop().expect("pushed above");
        same.reverse();
        let (pattern, _) = pattern?;
        Ok(CExpr::Exists(Box::new(Exists {
            stateful: stateful(&pattern),
            pattern,
            negated,
            same,
            terms,
        })))
    }

    fn boxed(&mut self, e: &Expr, names: Names<'_, 's>) -> Result<Box<CExpr>> {
        self.expr_with(e, names).map(Box::new)
    }

    fn exprs(&mut self, es: &[Expr], names: Names<'_, 's>) -> Result<Vec<CExpr>> {
        let mut out = Vec::with_capacity(es.len());
        for e in es {
            out.push(self.expr_with(e, names)?);
        }
        Ok(out)
    }

    /// The list of an `IN`.
    fn members(&mut self, list: &[Expr], names: Names<'_, 's>) -> Result<Vec<Member>> {
        let mut out = Vec::new();
        for e in list {
            self.store.tick();
            let item = self.expr_with(e, names)?;
            let CExpr::Const(t) = item else {
                out.push(Member::Expr(item));
                continue;
            };
            if !matches!(out.last(), Some(Member::Constants(_))) {
                out.push(Member::Constants(Box::default()));
            }
            if let Some(Member::Constants(constants)) = out.last_mut() {
                constants.insert(self.store.id(t));
            }
        }
        Ok(out)
    }

    /// The operands of a chain of arithmetic operators after the first one.
    fn terms(
        &mut self,
        rest: &[(ArithOp, Expr)],
        names: Names<'_, 's>,
    ) -> Result<Vec<(ArithOp, CExpr)>> {
        let mut out = Vec::with_capacity(rest.len());
        for (op, e) in rest {
            out.push((*op, self.expr_with(e, names)?));
        }
        Ok(out)
    }

    // ----- queries -----

    /// Compiles a query in the current scope.
    pub(crate) fn query(&mut self, q: &ast::Query) -> Result<(Op, Columns)> {
        let (op, columns, _) = self.query_and_scope(q)?;
        Ok((op, columns))
    }

    /// The same, and the variables in scope in the pattern.
    fn query_and_scope(&mut self, q: &ast::Query) -> Result<(Op, Columns, Scope)> {
        let outermost = self.scopes.len() == 1;
        let (op, scope) = self.scoped_group(&q.pattern)?;
        let mut input = scope.vars.clone();
        input.retain(|v| !v.starts_with("_:"));
        if outermost {
            extend_new(&mut input, self.params.iter());
        }
        let (op, columns) = self.modifiers(q, op, input)?;
        Ok((op, columns, scope))
    }

    /// The clauses after the pattern (sections 18.2.4 and 18.2.5); `op` gives its solutions and
    /// `input` are the variables in scope in it.
    fn modifiers(&mut self, q: &ast::Query, mut op: Op, input: Vec<Var>) -> Result<(Op, Columns)> {
        let items = match &q.form {
            Form::Select { projection, .. } => projection.as_deref(),
            _ => None,
        };
        let items = items.unwrap_or_default();
        let grouped = q.is_grouped();
        let select_all = matches!(&q.form, Form::Select { projection, .. } if projection.is_none());
        if grouped && select_all {
            return err(
                q.position,
                "SELECT * is not allowed with GROUP BY or aggregates",
            );
        }
        let mut level = Level {
            grouped,
            pattern: input.iter().cloned().collect(),
            input,
            visible: HashSet::new(),
            aggs: Vec::new(),
        };
        let (keys, assigned) = self.grouping(q, &mut level)?;
        if !assigned.is_empty() {
            op = then(op, Step::Extend(assigned));
        }
        let mut having = Vec::with_capacity(q.having.len());
        for (e, at) in &q.having {
            having.push(self.level_expr(e, *at, &mut level)?);
        }
        let values = q.values.iter().flat_map(|v| &v.vars);
        level.visible.extend(values.clone().cloned());
        let (assigned, columns) = if select_all || matches!(q.form, Form::Describe(None)) {
            // `*`: every variable that is visible now, in order of appearance.
            let mut vars = if grouped {
                q.group_by
                    .iter()
                    .filter_map(grouped_name)
                    .cloned()
                    .collect()
            } else {
                level.input.clone()
            };
            extend_new(&mut vars, values);
            let columns = vars.into_iter().map(|v| (v.clone(), self.slot(&v)));
            (Vec::new(), columns.collect())
        } else {
            self.projection(items, &mut level)?
        };
        let order = self.order(q, &mut level)?;
        if grouped {
            op = Op::Group {
                input: Box::new(op),
                keys,
                aggs: level.aggs,
            };
        }
        if !having.is_empty() {
            op = Op::Filter(having, Box::new(op));
        }
        if let Some(v) = &q.values {
            let t = self.table(v);
            op = join(op, t);
        }
        if !assigned.is_empty() {
            op = then(op, Step::Extend(assigned));
        }
        if !order.is_empty() {
            op = Op::OrderBy(Box::new(op), order);
        }
        Ok((op, columns))
    }

    /// The conditions of `GROUP BY`: the slots to group by, and the expressions to assign to
    /// some of them before.
    ///
    /// "GROUP BY (?x + ?y AS ?z) ... is equivalent to { ... BIND (?x + ?y AS ?z) } GROUP BY ?z"
    /// (section 11.2): later conditions and the aggregates see `?z`, and it must be new.
    fn grouping(&mut self, q: &ast::Query, level: &mut Level) -> Result<(Vec<Slot>, Assigned)> {
        let mut keys = Vec::with_capacity(q.group_by.len());
        let mut assigned = Vec::new();
        let mut aliases: HashSet<&Var> = HashSet::new();
        for (e, alias) in &q.group_by {
            if let (Expr::Var(v), None) = (e, alias) {
                level.visible.insert(v.clone());
                keys.push(self.slot(v));
                continue;
            }
            let e = self.expr(e)?;
            let slot = match alias {
                Some((v, at)) => {
                    if level.pattern.contains(v) || !aliases.insert(v) {
                        return err(
                            *at,
                            format!("GROUP BY assigns ?{v}, which is already in scope"),
                        );
                    }
                    level.visible.insert(v.clone());
                    self.slot(v)
                }
                // A condition without a name: it groups, but SELECT cannot name it.
                None => self.fresh(),
            };
            assigned.push((slot, e));
            keys.push(slot);
        }
        Ok((keys, assigned))
    }

    /// The items of `SELECT`: the assignments of `AS`, and the columns.
    fn projection(
        &mut self,
        items: &[ast::Projection],
        level: &mut Level,
    ) -> Result<(Assigned, Columns)> {
        let mut assigned = Vec::new();
        let mut columns = Vec::with_capacity(items.len());
        let mut projected: HashSet<&Var> = HashSet::with_capacity(items.len());
        for item in items {
            let v = &item.var;
            if let Some(e) = &item.expr {
                // Grouping hides the other variables of the pattern (section 18.2.4.4), but "it is an
                // error for aggregates to project variables with a name already used in ... the
                // WHERE clause" (section 11.1).
                let of_pattern = level.pattern.contains(v) && (!level.grouped || e.has_aggregate());
                if projected.contains(v) || of_pattern || level.visible.contains(v) {
                    return err(
                        item.position,
                        format!("?{v} is already in scope; choose another name"),
                    );
                }
                let e = self.level_expr(e, item.position, level)?;
                assigned.push((self.slot(v), e));
                level.visible.insert(v.clone());
            } else if level.hides(v) {
                return err(
                    item.position,
                    format!(
                        "?{v} is neither grouped nor an aggregate; with GROUP BY, SELECT may only \
                         name grouped variables"
                    ),
                );
            }
            if projected.insert(v) {
                columns.push((v.clone(), self.slot(v)));
            }
        }
        Ok((assigned, columns))
    }

    /// An expression of `SELECT` or `HAVING`, at byte offset `at`.
    fn level_expr(&mut self, e: &Expr, at: usize, level: &mut Level) -> Result<CExpr> {
        self.expr_with(e, &mut |t, name| match name {
            Name::Aggregate(a) => t.aggregate(a, level),
            Name::Var(v) if level.hides(v) => err(
                at,
                format!("?{v} is used outside an aggregate but not grouped"),
            ),
            Name::Var(v) => Ok(t.slot(v)),
        })
    }

    /// The conditions of `ORDER BY`. A variable of the pattern that grouping hides is sampled
    /// ("For each unaggregated variable V in X: Replace V with Sample(V)", section 18.2.4.1).
    fn order(&mut self, q: &ast::Query, level: &mut Level) -> Result<Vec<(CExpr, bool)>> {
        let mut samples: HashMap<Var, Slot> = HashMap::new();
        let mut order = Vec::with_capacity(q.order_by.len());
        for o in &q.order_by {
            let e = self.expr_with(&o.expr, &mut |t, name| match name {
                Name::Aggregate(a) => t.aggregate(a, level),
                Name::Var(v) if level.hides(v) && level.pattern.contains(v) => {
                    if let Some(&s) = samples.get(v) {
                        return Ok(s);
                    }
                    let sample = ast::Aggregate {
                        func: AggFunc::Sample,
                        distinct: false,
                        expr: Some(Expr::Var(v.clone())),
                        separator: None,
                    };
                    let s = t.aggregate(&sample, level)?;
                    samples.insert(v.clone(), s);
                    Ok(s)
                }
                Name::Var(v) => Ok(t.slot(v)),
            })?;
            order.push((e, o.descending));
        }
        Ok(order)
    }

    /// Adds an aggregate to those of the query level and returns the slot of its value.
    fn aggregate(&mut self, a: &ast::Aggregate, level: &mut Level) -> Result<Slot> {
        let over = match &a.expr {
            Some(e) => Over::Values(self.expr(e)?),
            None => Over::Solutions(level.input.iter().map(|v| self.slot(v)).collect()),
        };
        let s = self.fresh();
        level.aggs.push((
            s,
            Agg {
                func: a.func,
                distinct: a.distinct,
                over,
                separator: a.separator.clone().unwrap_or_else(|| " ".into()),
            },
        ));
        Ok(s)
    }

    /// A subquery: its own variable scope; only the projected variables are visible outside.
    fn subquery(&mut self, q: &ast::Query) -> Result<(Op, Scope)> {
        self.scopes.push(HashMap::new());
        let result = self.query_and_scope(q);
        let scope = self.scopes.pop().expect("pushed above");
        let (mut op, columns, inside) = result?;
        if !self.exists.is_empty() {
            self.correlate(scope);
        }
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
        Ok((op, scope_of_subquery(q, |scope| *scope = inside)))
    }

    /// Treats the query to compile like the pattern of an `EXISTS`: its variables may have values
    /// from outside. (But its triple terms are no constants. The values come as if `VALUES` gave them.)
    pub(crate) fn open(&mut self) {
        self.exists.push(Given::default());
    }

    /// After [`Translator::open`] and the query: the slots of those of `vars` that it has, and
    /// [`Exists::same`].
    pub(crate) fn opened(&mut self, vars: &[Var]) -> (Columns, Vec<(Slot, Slot)>) {
        let mut same = self.exists.pop().expect("an open query").same;
        same.reverse();
        let slot = |v: &Var| self.scopes[0].get(v).map(|&s| (v.clone(), s));
        (vars.iter().filter_map(slot).collect(), same)
    }

    /// Relates the variables of a subquery to those around it for the enclosing `EXISTS`, which
    /// replaces "every occurrence of a variable v in pattern by μ(v)" (section 18.6): also of
    /// those the subquery does not project.
    fn correlate(&mut self, scope: HashMap<Var, Slot>) {
        let mut inner: Vec<(Slot, Var)> = scope.into_iter().map(|(v, s)| (s, v)).collect();
        inner.retain(|(_, v)| !v.starts_with("_:"));
        inner.sort_unstable();
        for (s, v) in inner {
            let outer = self.slot(&v);
            let given = self.exists.last_mut().expect("an EXISTS");
            given.same.push((outer, s));
        }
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
            TermPat::Triple(t) => {
                let parts = [&t.subject, &t.predicate, &t.object];
                TPos::Triple(Box::new(parts.map(|part| self.tpos(part))))
            }
        }
    }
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
        (a, b) => match only_service(b) {
            Ok(call) => then(a, Step::Service(call)),
            Err(b) => then(a, Step::Join(b)),
        },
    }
}

/// `OPTIONAL { b }` with the filters that stand in it. The values before a service narrow the request.
fn left_join(b: Op, condition: Option<CExpr>) -> Step {
    match only_service(b) {
        Ok(mut call) => {
            (call.optional, call.condition) = (true, condition);
            Step::Service(call)
        }
        Err(b) => Step::LeftJoin(b, condition),
    }
}

/// The call of a service if that is all that the operator does, or else the operator.
fn only_service(op: Op) -> std::result::Result<Box<Call>, Op> {
    match op {
        Op::Steps(first, mut steps) if matches!((&*first, &steps[..]), (Op::Unit, [Step::Service(c)]) if !c.optional) => {
            match steps.pop() {
                Some(Step::Service(call)) => Ok(call),
                _ => unreachable!("it is the only step"),
            }
        }
        op => Err(op),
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
        xsd::DATE => xsd::DATE,
        xsd::DATE_TIME => xsd::DATE_TIME,
        _ => return None,
    })
}

/// The variable a condition of `GROUP BY` groups by, if it has a name.
fn grouped_name((e, alias): &(Expr, Option<(Var, usize)>)) -> Option<&Var> {
    match (e, alias) {
        (_, Some((v, _))) | (Expr::Var(v), None) => Some(v),
        _ => None,
    }
}

/// Appends those of `more` that `vars` does not have.
fn extend_new<'v>(vars: &mut Vec<Var>, more: impl Iterator<Item = &'v Var>) {
    let mut known: HashSet<Var> = vars.iter().cloned().collect();
    vars.extend(more.filter(|v| known.insert((*v).clone())).cloned());
}

/// The in-scope variables of a group graph pattern (section 18.2.1), in order of first
/// appearance (hidden variables included).
#[derive(Default)]
struct Scope {
    vars: Vec<Var>,
    known: HashSet<Var>,
}

impl Scope {
    fn add(&mut self, v: &Var) {
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::SCOPE_VARIABLES, 1);
        if !self.known.contains(v) {
            self.known.insert(v.clone());
            self.vars.push(v.clone());
        }
    }

    fn extend<'v>(&mut self, vars: impl IntoIterator<Item = &'v Var>) {
        for v in vars {
            self.add(v);
        }
    }

    /// Adds the variables of a group inside.
    fn append(&mut self, inner: Scope) {
        if self.vars.is_empty() {
            *self = inner;
        } else {
            self.extend(&inner.vars);
        }
    }

    fn add_group(&mut self, g: &Group) {
        let elems = match g {
            Group::SubSelect(q) => {
                return self.append(scope_of_subquery(q, |scope| scope.add_group(&q.pattern)));
            }
            Group::Elems(elems) => elems,
        };
        for e in elems {
            match e {
                Elem::Triples(ts) => ts.iter().for_each(|t| t.each_var(&mut |v| self.add(v))),
                Elem::Optional(p) => self.add_group(p),
                Elem::Union(ps) => ps.iter().for_each(|p| self.add_group(p)),
                Elem::Graph(name, group) | Elem::Service { name, group, .. } => {
                    self.extend(name.var());
                    self.add_group(group);
                }
                Elem::Bind(_, v, _) => self.add(v),
                Elem::Values(values) => self.extend(&values.vars),
                Elem::Filter(_) | Elem::Minus(_) => {}
            }
        }
    }
}

/// What a subquery puts in scope; `pattern` adds the variables of its pattern if `*` asks for them.
fn scope_of_subquery(q: &ast::Query, pattern: impl FnOnce(&mut Scope)) -> Scope {
    let mut scope = Scope::default();
    if let Form::Select {
        projection: Some(items),
        ..
    } = &q.form
    {
        scope.extend(items.iter().map(|item| &item.var));
    } else {
        pattern(&mut scope);
        scope.extend(q.values.iter().flat_map(|values| &values.vars));
    }
    scope
}

/// The variables in scope in a group that is not compiled.
pub(crate) fn scope_vars_group(g: &Group) -> Vec<Var> {
    let mut scope = Scope::default();
    scope.add_group(g);
    scope.vars
}

/// Compiles a query with translator `t` (which may hold an initial solution).
pub(crate) fn compile_with(t: &mut Translator<'_>, q: &ast::Query) -> Result<Plan> {
    let (mut op, columns) = t.query(q)?;
    let output = match &q.form {
        Form::Select { .. } => Output::Select(columns.clone()),
        Form::Ask => Output::Ask,
        Form::Construct(template) => Output::Construct(t.template(template)),
        Form::Describe(targets) => Output::Describe(match targets {
            Some(ts) => ts.iter().map(|x| t.tpos(x)).collect(),
            None => columns.iter().map(|(_, s)| TPos::Var(*s)).collect(),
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
    Ok(Plan {
        op,
        slots: t.names.len(),
        names: t.names.clone(),
        output,
        refused: t.refused.take(),
        unasked: std::mem::take(&mut t.unasked),
    })
}

#[cfg(test)]
mod tests {
    use crate::graph::work;
    use crate::rdf::{Format, ParseOptions, parse};
    use crate::sparql::{QueryOptions, query};

    /// The variables that a query with `depth` groups `open` in each other, the innermost with 50
    /// variables, adds to scopes.
    fn additions(open: &str, depth: usize) -> usize {
        let s = parse("", Format::Turtle, &ParseOptions::default(), "").unwrap();
        let inner: String = (0..50).map(|i| format!("?s <p:p> ?v{i} . ")).collect();
        let unclosed = open.matches('{').count() - open.matches('}').count();
        let (open, close) = (open.repeat(depth), "}".repeat(unclosed * depth));
        let text = format!("SELECT * {{ {open} {inner} {close} }}");
        work::take(&work::SCOPE_VARIABLES);
        query(&s, &text, &QueryOptions::default()).unwrap();
        work::take(&work::SCOPE_VARIABLES)
    }

    #[test]
    fn variables_in_scope_are_computed_once_for_each_group() {
        for open in ["OPTIONAL {", "GRAPH <g:g> {", "{} UNION {", "{ SELECT * {"] {
            // A group that has nothing else takes over the scope of the group inside.
            assert_eq!(additions(open, 32), additions(open, 4), "{open}");
            // Otherwise each group adds the variables of the group inside once.
            let open = format!("?s <p:q> ?w . {open}");
            let (shallow, deep) = (additions(&open, 4), additions(&open, 32));
            assert!(deep <= 8 * shallow, "{open}: {shallow} and {deep}");
        }
    }
}
