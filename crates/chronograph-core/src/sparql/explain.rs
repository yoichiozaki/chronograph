//! [`explain`]: the plan of a SPARQL query, read off the algebra that is evaluated.
//!
//! Nothing here decides anything. The order of the triple patterns comes from the function that the
//! evaluation calls (`Eval::next_atom`), or from the evaluation itself if the query was run, and the counts
//! of a run are noted by the operators, in a [`Trace`] that exists only then.

use std::any::TypeId;
use std::collections::HashMap;
use std::ptr;

use super::algebra::{
    Agg, Atom, CExpr, Member, Op, Output, Over, PTerm, PathOp, Plan, Slot, Step, TriplePat,
};
use super::ast::{AggFunc, ArithOp, CmpOp, TermPat};
use super::eval::{Bound, Eval, Random, Row};
use super::service::Call;
use super::store::{GraphSel, Store, Tid, UNBOUND};
use super::{QueryOptions, evaluate, inputs, parser, standing, translate};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::plan::{PlanStep, QueryPlan, short};
use crate::rdf::mapping::require_rdf_graph;
use crate::rdf::{Term, xsd};

/// How [`query`](super::query) answers `text` on `snapshot`: the steps, and for every triple pattern how
/// its triples are found and how many there are. With `run` the query is run too, and every step has
/// the number of solutions that it gave and of triples that it read.
///
/// The options are those of the query, and so are the errors; without `run` only those for a query
/// that is refused before it runs. An index that the choice needs and `snapshot` does not have is built
/// and dropped again, which takes a pass over the data: later queries find everything as it was.
///
/// ```
/// use chronograph_core::rdf::{self, Format, ParseOptions};
/// use chronograph_core::sparql::{self, QueryOptions};
///
/// let s = rdf::parse(
///     "PREFIX : <http://ex/> :a :knows :b , :c . :b :name \"Bo\" .",
///     Format::Turtle,
///     &ParseOptions::default(),
///     "v1",
/// )?;
/// let text = "PREFIX : <http://ex/> SELECT ?n { ?x :knows ?y . ?y :name ?n }";
/// let plan = sparql::explain(&s, text, &QueryOptions::default(), false)?;
/// assert_eq!(plan.to_string(), "\
/// ?y :name ?n  <- predicate :name, 1 candidate
/// ?x :knows ?y  <- object ?y
/// SELECT ?n
/// standing query: maintained");
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn explain(
    snapshot: &Snapshot,
    text: &str,
    options: &QueryOptions,
    run: bool,
) -> Result<QueryPlan> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    let q = parser::parse_query(text, options.base.as_deref())?;
    let (bindings, settings) = inputs(&q, options)?;
    let mut store = Store::apart(snapshot);
    let services = settings.service.is_some();
    let (plan, dataset) = translate(&mut store, &q, &bindings, services)?;
    if run {
        store.trace = Some(Box::default());
        evaluate(&mut store, &plan, dataset.clone(), settings.clone())?;
    }
    let trace = store.trace.take();
    let reason = if services {
        // A standing query calls no service, so its plan is another one.
        match translate(&mut store, &q, &bindings, false) {
            Ok((plan, dataset)) => standing::why_recomputed(&plan, &store, dataset),
            Err(Error::InvalidArgument(why)) => Some(why),
            Err(e) => return Err(e),
        }
    } else {
        standing::why_recomputed(&plan, &store, dataset.clone())
    };
    let mut prefixes: Vec<(String, String)> = parser::prefixes(text, options.base.as_deref())?
        .into_iter()
        .collect();
    // The longest namespace first, and one order for equal ones.
    prefixes.sort_by(|(p, a), (q, b)| (b.len(), p).cmp(&(a.len(), q)));
    let mut random = Random::new(0);
    let mut walk = Walk {
        ev: Eval::new(&mut store, plan.slots, dataset, settings, &mut random),
        plan: &plan,
        trace,
        prefixes,
        texts: HashMap::new(),
        each_graph: false,
    };
    Ok(QueryPlan {
        steps: walk.query()?,
        maintained: reason.is_none(),
        reason,
        rebuilds: Vec::new(),
    })
}

/// What the steps of a query did in one run.
#[derive(Default)]
pub(crate) struct Trace {
    /// Rows given and triples read, by the place in memory of what the plan has for a step: it stays where
    /// it is while the query runs. (A step and the operator in it can be in the same place.)
    counts: HashMap<(usize, TypeId), (u64, u64)>,
    /// The first order in which the atoms of each pattern were matched, as far as it got.
    orders: HashMap<usize, Vec<usize>>,
    /// Whether the pattern of a join was matched for itself, and whether for every solution before it.
    joins: HashMap<usize, [bool; 2]>,
    /// The requests of a service that had values of a variable: behind the pattern, and in it.
    sent: HashMap<(usize, Slot), [u64; 2]>,
}

impl Trace {
    pub(super) fn join(&mut self, atoms: &[Atom], for_each: bool) {
        let seen = self.joins.entry(atoms.as_ptr() as usize).or_default();
        seen[usize::from(for_each)] = true;
    }

    pub(super) fn asked(
        &mut self,
        call: &Call,
        behind: impl Iterator<Item = Slot>,
        inside: impl Iterator<Item = Slot>,
    ) {
        let call = ptr::from_ref(call) as usize;
        for (s, place) in behind.map(|s| (s, 0)).chain(inside.map(|s| (s, 1))) {
            self.sent.entry((call, s)).or_default()[place] += 1;
        }
    }

    pub(super) fn count<T: 'static>(&mut self, of: &T, rows: u64, tried: u64) {
        let count = self.counts.entry(key(of)).or_default();
        count.0 += rows;
        count.1 += tried;
    }

    pub(super) fn order<'q>(&mut self, atoms: &[Atom], so_far: impl Iterator<Item = &'q Atom>) {
        let at = |atom: &Atom| atoms.iter().position(|a| ptr::eq(a, atom));
        let order: Vec<usize> = so_far.filter_map(at).collect();
        let known = self.orders.entry(atoms.as_ptr() as usize).or_default();
        if order.len() > known.len() && order.starts_with(known) {
            *known = order;
        }
    }
}

fn key<T: 'static>(of: &T) -> (usize, TypeId) {
    (ptr::from_ref(of) as usize, TypeId::of::<T>())
}

/// Whether a variable has a value at some point of the query.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Known {
    No,
    /// In some solutions.
    Maybe,
    Yes,
    /// From the solution that an enclosing `EXISTS` is evaluated for.
    Outer,
}

/// The variables at some point of the query.
struct Vars {
    known: Vec<Known>,
    /// The values that are the same in all solutions.
    row: Row,
}

impl Clone for Vars {
    fn clone(&self) -> Vars {
        Vars {
            known: self.known.clone(),
            row: self.row.renewed(),
        }
    }
}

impl Vars {
    fn bind(&mut self, s: Slot, how: Known) {
        if matches!(self.known[s], Known::No | Known::Maybe) {
            self.known[s] = how;
        }
    }
}

struct Walk<'a> {
    ev: Eval<'a>,
    plan: &'a Plan,
    trace: Option<Box<Trace>>,
    prefixes: Vec<(String, String)>,
    /// What stands for the variables that the text does not name.
    texts: HashMap<Slot, String>,
    /// Whether the pattern is matched in one graph after the other.
    each_graph: bool,
}

type Steps = Vec<PlanStep>;

impl Walk<'_> {
    fn query(&mut self) -> Result<Steps> {
        let plan = self.plan;
        let start = Vars {
            known: vec![Known::No; plan.slots],
            row: self.ev.unit(),
        };
        let mut steps = Vec::new();
        for name in &plan.unasked {
            let name = match name {
                TermPat::Term(Term::Iri(iri)) => self.iri(iri.as_str()),
                TermPat::Var(v) => format!("?{v}"),
                other => unreachable!("a service is a variable or an IRI, not {other:?}"),
            };
            steps.push(PlanStep {
                kind: "service",
                part: format!("SERVICE SILENT {name}"),
                access: Some("service"),
                lookup: "no function to ask, one solution without bindings".into(),
                rows: self.trace.as_ref().map(|_| 1),
                tried: self.trace.as_ref().map(|_| 0),
                ..PlanStep::default()
            });
        }
        self.op(&plan.op, &start, &mut steps)?;
        let (kind, part) = match &plan.output {
            Output::Select(_) => return Ok(steps),
            Output::Ask => ("ask", "ASK"),
            Output::Construct(_) => ("construct", "CONSTRUCT"),
            Output::Describe(_) => ("describe", "DESCRIBE"),
        };
        steps.push(self.step(kind, part.into(), &plan.op));
        Ok(steps)
    }

    /// A step with the rows that `of` gave.
    fn step<T: 'static>(&self, kind: &'static str, part: String, of: &T) -> PlanStep {
        PlanStep {
            kind,
            part,
            rows: self.counts(of).map(|(rows, _)| rows),
            ..PlanStep::default()
        }
    }

    fn counts<T: 'static>(&self, of: &T) -> Option<(u64, u64)> {
        let trace = self.trace.as_ref()?;
        Some(trace.counts.get(&key(of)).copied().unwrap_or_default())
    }

    /// Adds the steps of an operator that starts with the variables `outer`, and gives those after it.
    fn op(&mut self, op: &Op, outer: &Vars, out: &mut Steps) -> Result<Vars> {
        match op {
            Op::Unit => Ok(outer.clone()),
            Op::Bgp(atoms) => self.pattern(atoms, outer, out),
            Op::Steps(first, steps) => {
                let mut vars = self.op(first, outer, out)?;
                let mut steps = &steps[..];
                let empty = match &**first {
                    Op::Bgp(atoms) => atoms.is_empty(),
                    first => matches!(first, Op::Unit),
                };
                if empty && let [Step::Join(b), rest @ ..] = steps {
                    // A join with the one empty solution at the start changes nothing.
                    vars = self.op(b, outer, out)?;
                    steps = rest;
                }
                for step in steps {
                    vars = self.element(step, vars, outer, out)?;
                }
                Ok(vars)
            }
            Op::Filter(fs, a) => {
                let vars = self.op(a, outer, out)?;
                let mut step = self.filter(fs, &vars)?;
                step.rows = self.counts(op).map(|(rows, _)| rows);
                out.push(step);
                Ok(vars)
            }
            Op::Union(ops) => self.union(op, ops, outer, out),
            Op::Graph(name, inner) => self.graph(op, *name, inner, outer, out),
            Op::Table(slots, rows) => {
                let mut vars = outer.clone();
                for (i, &s) in slots.iter().enumerate() {
                    let bound = rows.iter().filter(|row| row[i].is_bound()).count();
                    if bound > 0 {
                        let all = bound == rows.len();
                        vars.bind(s, if all { Known::Yes } else { Known::Maybe });
                    }
                    if let [only] = &rows[..]
                        && vars.known[s] == Known::Yes
                    {
                        vars.row[s] = only[i];
                    }
                }
                let mut step = self.step("values", format!("VALUES {}", self.vars(slots)), op);
                step.binds = self.new_names(outer, &vars);
                out.push(step);
                Ok(vars)
            }
            Op::Group { input, keys, aggs } => {
                let from = self.op(input, outer, out)?;
                let mut vars = outer.clone();
                for &s in keys {
                    vars.bind(s, from.known[s]);
                    vars.row[s] = from.row[s];
                }
                let mut nested = Vec::new();
                let mut texts = Vec::new();
                for (s, agg) in aggs {
                    if let Over::Values(e) = &agg.over {
                        self.exists(e, &from, &mut nested)?;
                    }
                    let text = self.aggregate(agg)?;
                    self.texts.insert(*s, text.clone());
                    texts.push(text);
                    vars.bind(*s, Known::Maybe);
                }
                let texts = texts.join(", ");
                let part = match (keys.is_empty(), texts.is_empty()) {
                    (true, _) => format!("one group: {texts}"),
                    (false, true) => format!("GROUP BY {}", self.vars(keys)),
                    (false, false) => format!("GROUP BY {}: {texts}", self.vars(keys)),
                };
                let mut step = self.step("group", part, op);
                step.binds = self.new_names(&from, &vars);
                step.steps = nested;
                out.push(step);
                Ok(vars)
            }
            Op::OrderBy(a, conds) => {
                let vars = self.op(a, outer, out)?;
                let mut nested = Vec::new();
                let mut texts = Vec::new();
                for (e, descending) in conds {
                    self.exists(e, &vars, &mut nested)?;
                    let e = self.expr(e)?;
                    texts.push(if *descending { format!("DESC({e})") } else { e });
                }
                let mut step = self.step("order", format!("ORDER BY {}", texts.join(" ")), op);
                step.steps = nested;
                out.push(step);
                Ok(vars)
            }
            Op::Project(a, map) => {
                let from = self.op(a, outer, out)?;
                let mut vars = outer.clone();
                for &(a, b) in map {
                    if from.known[a] != Known::No {
                        vars.bind(b, from.known[a]);
                        vars.row[b] = from.row[a];
                    }
                }
                let slots: Vec<Slot> = map.iter().map(|&(_, s)| s).collect();
                out.push(self.step("select", format!("SELECT {}", self.vars(&slots)), op));
                Ok(vars)
            }
            Op::Distinct(a) => {
                let vars = self.op(a, outer, out)?;
                out.push(self.step("distinct", "DISTINCT".into(), op));
                Ok(vars)
            }
            Op::Slice(a, offset, limit) => {
                let vars = self.op(a, outer, out)?;
                let mut parts = Vec::new();
                parts.extend(limit.map(|n| format!("LIMIT {n}")));
                parts.extend((*offset > 0).then(|| format!("OFFSET {offset}")));
                out.push(self.step("limit", parts.join(" "), op));
                Ok(vars)
            }
        }
    }

    fn union(&mut self, op: &Op, ops: &[Op], outer: &Vars, out: &mut Steps) -> Result<Vars> {
        let mut step = self.step("union", "UNION".into(), op);
        let mut ends = Vec::with_capacity(ops.len());
        for (i, branch) in ops.iter().enumerate() {
            let mut of = self.step("branch", format!("branch {}", i + 1), branch);
            ends.push(self.op(branch, outer, &mut of.steps)?);
            step.steps.push(of);
        }
        let mut vars = outer.clone();
        for s in 0..self.plan.slots {
            if ends.iter().all(|end| end.known[s] == Known::Yes) {
                vars.bind(s, Known::Yes);
            } else if ends.iter().any(|end| end.known[s] != Known::No) {
                vars.bind(s, Known::Maybe);
            }
        }
        step.binds = self.new_names(outer, &vars);
        out.push(step);
        Ok(vars)
    }

    /// Adds what an element of a group does to the solutions of those before it.
    fn element(
        &mut self,
        element: &Step,
        mut vars: Vars,
        outer: &Vars,
        out: &mut Steps,
    ) -> Result<Vars> {
        let before = vars.clone();
        let mut step = match element {
            // As `Stage::start` decides: matched for every solution if they share a variable.
            Step::Join(Op::Bgp(atoms)) if self.for_each(&vars, atoms) != Some(false) => {
                let at = out.len();
                let after = self.pattern(atoms, &vars, out)?;
                if self.for_each(&vars, atoms).is_none() {
                    let shared = self.vars(&shared(&vars, atoms, Known::Maybe));
                    out[at].lookup += &format!(
                        ", or a join with all matches if the first solution has no value of {shared}"
                    );
                }
                return Ok(after);
            }
            Step::Join(b) => {
                let mut step = self.step("join", String::new(), element);
                let right = self.op(b, outer, &mut step.steps)?;
                step.part = format!("join{}", self.common(&vars, &right));
                for s in 0..self.plan.slots {
                    if matches!(right.known[s], Known::Yes | Known::Maybe) {
                        vars.bind(s, right.known[s]);
                        if !vars.row[s].is_bound() {
                            vars.row[s] = right.row[s];
                        }
                    }
                }
                step
            }
            Step::LeftJoin(b, f) => {
                let mut step = self.step("optional", "OPTIONAL".into(), element);
                let right = if let Op::Bgp(atoms) = b {
                    self.pattern(atoms, &vars, &mut step.steps)?
                } else {
                    let right = self.op(b, outer, &mut step.steps)?;
                    step.part += &self.common(&vars, &right);
                    right
                };
                for s in 0..self.plan.slots {
                    if vars.known[s] == Known::No && right.known[s] != Known::No {
                        vars.known[s] = Known::Maybe;
                    }
                }
                if let Some(f) = f {
                    let filter = self.condition(f, &vars)?;
                    step.steps.push(filter);
                }
                step
            }
            Step::Minus(b) => {
                let mut step = self.step("minus", String::new(), element);
                let right = self.op(b, outer, &mut step.steps)?;
                step.part = format!("MINUS{}", self.common(&vars, &right));
                step
            }
            Step::Service(call) => {
                let optional = if call.optional { "OPTIONAL " } else { "" };
                let silent = if call.silent { "SILENT " } else { "" };
                let name = self.term(call.service)?;
                let part = format!("{optional}SERVICE {silent}{name}");
                let mut step = self.step("service", part, element);
                step.tried = self.counts(&**call).map(|(_, requests)| requests);
                step.access = Some("service");
                step.lookup = self.request(call, &vars);
                for &(_, s) in &call.vars {
                    // (The answer can leave out every variable.)
                    vars.bind(s, Known::Maybe);
                }
                if let Some(f) = &call.condition {
                    let filter = self.condition(f, &vars)?;
                    step.steps.push(filter);
                }
                step
            }
            Step::Extend(items) => {
                let mut step = self.step("bind", String::new(), element);
                let mut texts = Vec::new();
                for (s, e) in items {
                    self.exists(e, &vars, &mut step.steps)?;
                    texts.push(format!("BIND ({} AS {})", self.expr(e)?, self.var(*s)));
                    // (An expression that is an error gives no value.)
                    vars.bind(*s, Known::Maybe);
                }
                step.part = texts.join(" ");
                step
            }
        };
        step.binds = self.new_names(&before, &vars);
        out.push(step);
        Ok(vars)
    }

    fn graph(
        &mut self,
        op: &Op,
        name: PTerm,
        inner: &Op,
        outer: &Vars,
        out: &mut Steps,
    ) -> Result<Vars> {
        let text = self.term(name)?;
        let mut step = self.step("graph", format!("GRAPH {text}"), op);
        step.access = Some("graph");
        let graph = match name {
            PTerm::Const(t) => {
                step.lookup = format!("graph {text}");
                Some(self.ev.store.id_arc(t))
            }
            PTerm::Var(s) => {
                let all = self.ev.store.graph_names();
                let named = self.ev.dataset.named.as_ref();
                let read = |g: &&std::sync::Arc<str>| named.is_none_or(|named| named.contains(*g));
                if outer.known[s] == Known::Outer {
                    step.lookup = format!("graph {text}, bound before");
                } else {
                    step.lookup = "every named graph".into();
                    step.estimate = Some(all.iter().filter(read).count() as u64);
                }
                all.iter().find(read).cloned()
            }
        };
        let graph = graph.map_or(GraphSel::Default, GraphSel::Named);
        let graph = std::mem::replace(&mut self.ev.graph, graph);
        let each = matches!(name, PTerm::Var(_));
        let around = std::mem::replace(&mut self.each_graph, each);
        let vars = self.op(inner, outer, &mut step.steps);
        self.ev.graph = graph;
        self.each_graph = around;
        let mut vars = vars?;
        if let PTerm::Var(s) = name {
            vars.bind(s, Known::Yes);
        }
        step.binds = self.new_names(outer, &vars);
        out.push(step);
        Ok(vars)
    }

    /// Adds the atoms of a pattern in the order in which they are matched.
    fn pattern(&mut self, atoms: &[Atom], vars: &Vars, out: &mut Steps) -> Result<Vars> {
        // (Twice: a triple term inside another one can come after it.)
        for atom in atoms.iter().chain(atoms) {
            if let Atom::Term(t, [s, p, o], _) = atom {
                let (s, p, o) = (self.term(*s)?, self.predicate(*p)?, self.term(*o)?);
                self.texts.insert(*t, format!("<<( {s} {p} {o} )>>"));
            }
        }
        let recorded = self.trace.as_ref();
        let recorded = recorded.and_then(|t| t.orders.get(&(atoms.as_ptr() as usize)));
        let recorded = recorded.cloned().unwrap_or_default();
        let before = |k: &Known| match k {
            Known::No => Bound::No,
            _ => Bound::Before,
        };
        let mut bound: Vec<Bound> = vars.known.iter().map(before).collect();
        let mut left: Vec<usize> = (0..atoms.len()).collect();
        let mut after = vars.clone();
        for at in 0..atoms.len() {
            let known = recorded.get(at);
            let known = known.and_then(|k| left.iter().position(|i| i == k));
            let i = match known {
                Some(i) => i,
                None => self.ev.next_atom(atoms, &left, &bound, &vars.row),
            };
            let varies = self.varies(atoms, &left, i, &bound, vars);
            let atom = &atoms[left.remove(i)];
            let mut step = self.atom(atom, &bound, vars)?;
            if varies {
                step.lookup += ", or another pattern first, chosen for each row";
            }
            let old = after.clone();
            for t in atom.terms() {
                if let PTerm::Var(s) = t {
                    if bound[s] == Bound::No {
                        bound[s] = Bound::Here;
                    }
                    after.bind(s, Known::Yes);
                }
            }
            step.binds = self.new_names(&old, &after);
            out.push(step);
        }
        Ok(after)
    }

    /// Whether the choice of the next atom compares numbers of neighbors that only a solution has.
    fn varies(
        &self,
        atoms: &[Atom],
        left: &[usize],
        chosen: usize,
        bound: &[Bound],
        vars: &Vars,
    ) -> bool {
        const ONE_END: u64 = 1;
        let class = |k: usize| self.ev.score(&atoms[k], bound, &vars.row) >> 48;
        let of_row = |t: &PTerm| matches!(t, PTerm::Var(s) if bound[*s] == Bound::Before && !vars.row[*s].is_bound());
        let open =
            |&k: &usize| matches!(&atoms[k], Atom::Triple(t) if of_row(&t.s) || of_row(&t.o));
        let rivals = || left.iter().filter(|&&k| class(k) == ONE_END);
        class(left[chosen]) == ONE_END && rivals().count() > 1 && rivals().any(open)
    }

    /// An atom, and how its matches are found if these variables are bound.
    fn atom(&self, atom: &Atom, bound: &[Bound], vars: &Vars) -> Result<PlanStep> {
        let is_bound = |t: PTerm| match t {
            PTerm::Const(_) => true,
            PTerm::Var(s) => bound[s] != Bound::No,
        };
        let value = |t: PTerm| match t {
            PTerm::Const(c) => Some(c),
            PTerm::Var(s) => Some(vars.row[s]).filter(|t| t.is_bound()),
        };
        // A position by which triples are found.
        let found = |t: PTerm| {
            let maybe = |s: Slot| bound[s] == Bound::Before && vars.known[s] == Known::Maybe;
            let some = matches!(t, PTerm::Var(s) if maybe(s));
            let text = self.term(t)?;
            Ok::<_, crate::Error>(text + if some { " where it is bound" } else { "" })
        };
        let store = &self.ev.store;
        let mut estimate = None;
        let (kind, part, access, lookup) = match atom {
            Atom::Triple(TriplePat { s, p, o }) => {
                let part = [self.term(*s)?, self.predicate(*p)?, self.term(*o)?].join(" ");
                let (access, lookup) = match (is_bound(*s), is_bound(*p), is_bound(*o)) {
                    (true, _, true) => (
                        "ends",
                        format!("subject {} and object {}", found(*s)?, found(*o)?),
                    ),
                    (true, _, false) => {
                        estimate = value(*s).map(|t| store.degree(t, true));
                        ("subject", format!("subject {}", found(*s)?))
                    }
                    (false, _, true) => {
                        estimate = value(*o).map(|t| store.degree(t, false));
                        ("object", format!("object {}", found(*o)?))
                    }
                    (false, true, false) => {
                        let one = value(*p).filter(|_| !self.each_graph);
                        estimate = one.map(|p| store.predicate_count(p, &self.ev.graph));
                        let p = match p {
                            PTerm::Const(_) => self.predicate(*p)?,
                            PTerm::Var(_) => found(*p)?,
                        };
                        ("predicate", format!("predicate {p}"))
                    }
                    (false, false, false) => ("all triples", "all triples".into()),
                };
                ("triple", part, access, lookup)
            }
            Atom::Path(s, path, o) => {
                let part = [self.term(*s)?, self.path(path)?, self.term(*o)?].join(" ");
                let lookup = match (is_bound(*s), is_bound(*o)) {
                    (true, true) => format!("paths from {} to {}", found(*s)?, found(*o)?),
                    (true, false) => format!("paths from {}", found(*s)?),
                    (false, true) => format!("paths to {}", found(*o)?),
                    (false, false) => "paths from every node that can start one".into(),
                };
                ("path", part, "path", lookup)
            }
            Atom::Term(t, ..) => {
                let lookup = if is_bound(PTerm::Var(*t)) {
                    "parts of the triple term"
                } else {
                    "triple term of the parts"
                };
                ("term", self.var(*t), "parts", lookup.into())
            }
        };
        let counts = self.counts(atom);
        Ok(PlanStep {
            kind,
            part,
            access: Some(access),
            lookup,
            estimate,
            rows: counts.map(|(rows, _)| rows),
            tried: counts.filter(|_| access != "parts").map(|(_, tried)| tried),
            ..PlanStep::default()
        })
    }

    /// Whether the pattern of a join is matched for every solution before it; `None` if that differs, or
    /// depends on the first of them.
    fn for_each(&self, vars: &Vars, atoms: &[Atom]) -> Option<bool> {
        let joins = self.trace.as_ref().map(|trace| &trace.joins);
        match joins.and_then(|joins| joins.get(&(atoms.as_ptr() as usize))) {
            Some([true, true]) => None,
            Some([_, for_each]) => Some(*for_each),
            None if !shared(vars, atoms, Known::Yes).is_empty() => Some(true),
            None if !shared(vars, atoms, Known::Maybe).is_empty() => None,
            None => Some(false),
        }
    }

    /// What a service is asked for. A plan without a run does not know which values are blank nodes,
    /// which are not sent.
    fn request(&self, call: &Call, vars: &Vars) -> String {
        let requests = self.counts(call).map_or(0, |(_, requests)| requests);
        let sent = self.trace.as_ref().filter(|_| requests > 0);
        let sent = sent.map(|trace| &trace.sent);
        // The variables with a value in every request, and in some.
        let with = |slots: &mut dyn Iterator<Item = Slot>, place: usize| {
            let (mut every, mut some) = (Vec::new(), Vec::new());
            for s in slots {
                let times = sent.map(|sent| {
                    let times = sent.get(&(ptr::from_ref(call) as usize, s));
                    times.map_or(0, |times| times[place])
                });
                match times {
                    Some(0) => {}
                    Some(times) if times == requests => every.push(s),
                    Some(_) => some.push(s),
                    None if (vars.known[s] == Known::Outer) == (place == 1)
                        && vars.known[s] != Known::No =>
                    {
                        some.push(s);
                    }
                    None => {}
                }
            }
            (every, some)
        };
        let slots = || call.vars.iter().map(|&(_, s)| s);
        let names = call.inside.iter().flat_map(|inside| &inside.names);
        let behind = with(&mut slots(), 0);
        let inside = with(&mut names.map(|&(_, s)| s), 1);
        let asked: Vec<Slot> = slots().filter(|s| !inside.0.contains(s)).collect();
        let mut text = if asked.is_empty() {
            "asked whether there are solutions".to_string()
        } else {
            format!("asked for {}", self.vars(&asked))
        };
        for (slots, how) in [
            (&inside.0, " in the pattern"),
            (&inside.1, " in the pattern where they can be sent"),
            (&behind.0, ""),
            (&behind.1, " where they can be sent"),
        ] {
            if !slots.is_empty() {
                text += &format!(", with the values of {}{how}", self.vars(slots));
            }
        }
        text
    }

    /// A step for the condition of an `OPTIONAL`: its rows are the pairs of solutions that it accepts.
    fn condition(&mut self, f: &CExpr, vars: &Vars) -> Result<PlanStep> {
        let mut step = self.filter(std::slice::from_ref(f), vars)?;
        step.rows = self.counts(f).map(|(rows, _)| rows);
        Ok(step)
    }

    /// A step for the filters of a group.
    fn filter(&mut self, fs: &[CExpr], vars: &Vars) -> Result<PlanStep> {
        let mut step = PlanStep {
            kind: "filter",
            ..PlanStep::default()
        };
        // (The condition of an OPTIONAL is a conjunction, even of one filter.)
        let fs = match fs {
            [CExpr::And(es)] if es.len() == 1 => es,
            fs => fs,
        };
        let mut texts = Vec::with_capacity(fs.len());
        for f in fs {
            self.exists(f, vars, &mut step.steps)?;
            texts.push(format!("FILTER ({})", self.expr(f)?));
        }
        step.part = texts.join(" ");
        Ok(step)
    }

    /// Adds a step for every `EXISTS` of an expression that is evaluated with these variables.
    fn exists(&mut self, e: &CExpr, vars: &Vars, out: &mut Steps) -> Result<()> {
        match e {
            CExpr::Var(_) | CExpr::Const(_) | CExpr::Bound(_) | CExpr::Unknown => {}
            CExpr::Or(es) | CExpr::And(es) | CExpr::Builtin(_, es) => {
                for e in es {
                    self.exists(e, vars, out)?;
                }
            }
            CExpr::Not(e) | CExpr::Neg(e) | CExpr::Plus(e) | CExpr::Cast(_, e) => {
                self.exists(e, vars, out)?;
            }
            CExpr::Cmp(_, a, b) => {
                self.exists(a, vars, out)?;
                self.exists(b, vars, out)?;
            }
            CExpr::In(e, list, _) => {
                self.exists(e, vars, out)?;
                for m in list {
                    if let Member::Expr(e) = m {
                        self.exists(e, vars, out)?;
                    }
                }
            }
            CExpr::Arith(e, rest) => {
                self.exists(e, vars, out)?;
                for (_, e) in rest {
                    self.exists(e, vars, out)?;
                }
            }
            CExpr::Exists(e) => {
                // As `Eval::exists` puts the solution into the pattern.
                let mut inside = vars.clone();
                for known in &mut inside.known {
                    if *known != Known::No {
                        *known = Known::Outer;
                    }
                }
                for &(a, b) in &e.same {
                    inside.known[b] = inside.known[a];
                    inside.row[b] = inside.row[a];
                }
                for &(s, parts, _) in &e.terms {
                    let known = |t: &PTerm| match t {
                        PTerm::Const(_) => true,
                        PTerm::Var(s) => inside.known[*s] != Known::No,
                    };
                    if parts.iter().all(known) {
                        inside.known[s] = Known::Outer;
                    }
                }
                let not = if e.negated { "NOT " } else { "" };
                let mut step = self.step("exists", format!("{not}EXISTS"), &**e);
                step.tried = self.counts(&**e).map(|(_, asked)| asked);
                self.op(&e.pattern, &inside, &mut step.steps)?;
                out.push(step);
            }
        }
        Ok(())
    }

    // ----- texts -----

    /// The names of the variables that have a value in `after` and not in `before`.
    fn new_names(&self, before: &Vars, after: &Vars) -> Vec<String> {
        let new = |&s: &Slot| before.known[s] == Known::No && after.known[s] != Known::No;
        let names = (0..self.plan.slots)
            .filter(new)
            .map(|s| &self.plan.names[s]);
        let named = names.filter(|name| !name.starts_with("_:"));
        named.map(|name| name.to_string()).collect()
    }

    /// The variables that decide which solutions of two sides go together.
    fn common(&self, left: &Vars, right: &Vars) -> String {
        let of_rows = |k: Known| matches!(k, Known::Yes | Known::Maybe);
        let both = |&s: &Slot| of_rows(left.known[s]) && of_rows(right.known[s]);
        let slots: Vec<Slot> = (0..self.plan.slots).filter(both).collect();
        if slots.is_empty() {
            " without a common variable".into()
        } else {
            format!(" on {}", self.vars(&slots))
        }
    }

    fn vars(&self, slots: &[Slot]) -> String {
        let texts: Vec<String> = slots.iter().map(|&s| self.var(s)).collect();
        texts.join(" ")
    }

    fn var(&self, s: Slot) -> String {
        let name = &self.plan.names[s];
        match (self.texts.get(&s), name.strip_prefix("_:%")) {
            (Some(text), _) => text.clone(),
            (None, Some(number)) => format!("_:{number}"),
            (None, None) if name.starts_with("_:") => name.to_string(),
            (None, None) => format!("?{name}"),
        }
    }

    fn term(&self, t: PTerm) -> Result<String> {
        match t {
            PTerm::Var(s) => Ok(self.var(s)),
            PTerm::Const(t) => self.constant(t),
        }
    }

    fn predicate(&self, t: PTerm) -> Result<String> {
        const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        match t {
            PTerm::Const(t) if self.ev.store.id(t) == TYPE => Ok("a".into()),
            _ => self.term(t),
        }
    }

    fn constant(&self, t: Tid) -> Result<String> {
        if t == UNBOUND {
            return Ok("UNDEF".into());
        }
        Ok(match self.ev.store.term(t)? {
            Term::Iri(iri) => self.iri(iri.as_str()),
            Term::Literal(l)
                if [xsd::INTEGER, xsd::DECIMAL, xsd::BOOLEAN].contains(&l.datatype())
                    && !l.lexical().is_empty() =>
            {
                short(l.lexical())
            }
            other => short(&other.to_string()),
        })
    }

    /// An IRI with the prefix that the query declares for it, if what remains needs no escapes.
    fn iri(&self, iri: &str) -> String {
        let plain = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
        for (prefix, namespace) in &self.prefixes {
            if let Some(local) = iri.strip_prefix(namespace.as_str())
                && local.chars().all(plain)
                && !local.starts_with('-')
            {
                return format!("{prefix}:{local}");
            }
        }
        format!("<{iri}>")
    }

    fn path(&self, path: &PathOp) -> Result<String> {
        let list = |paths: &[PathOp], between: &str| {
            let texts: Result<Vec<String>> = paths.iter().map(|p| self.path(p)).collect();
            texts.map(|texts| format!("({})", texts.join(between)))
        };
        Ok(match path {
            PathOp::Link(p) => self.predicate(PTerm::Const(*p))?,
            PathOp::Inverse(p) => format!("^{}", self.path(p)?),
            PathOp::Seq(ps) => list(ps, "/")?,
            PathOp::Alt(ps) => list(ps, "|")?,
            PathOp::ZeroOrMore(p) => format!("{}*", self.path(p)?),
            PathOp::OneOrMore(p) => format!("{}+", self.path(p)?),
            PathOp::ZeroOrOne(p) => format!("{}?", self.path(p)?),
            PathOp::Negated(forward, inverse) => {
                let mut texts = Vec::new();
                for p in forward {
                    texts.push(self.predicate(PTerm::Const(*p))?);
                }
                for p in inverse {
                    texts.push(format!("^{}", self.predicate(PTerm::Const(*p))?));
                }
                format!("!({})", texts.join("|"))
            }
        })
    }

    fn aggregate(&self, agg: &Agg) -> Result<String> {
        let name = match agg.func {
            AggFunc::Count => "COUNT",
            AggFunc::Sum => "SUM",
            AggFunc::Min => "MIN",
            AggFunc::Max => "MAX",
            AggFunc::Avg => "AVG",
            AggFunc::Sample => "SAMPLE",
            AggFunc::GroupConcat => "GROUP_CONCAT",
        };
        let over = match &agg.over {
            Over::Values(e) => self.expr(e)?,
            Over::Solutions(_) => "*".into(),
        };
        let distinct = if agg.distinct { "DISTINCT " } else { "" };
        Ok(format!("{name}({distinct}{over})"))
    }

    fn list(&self, es: &[CExpr], between: &str) -> Result<String> {
        let texts: Result<Vec<String>> = es.iter().map(|e| self.operand(e)).collect();
        Ok(texts?.join(between))
    }

    /// An expression inside another one: in parentheses if it has an operator between its parts.
    fn operand(&self, e: &CExpr) -> Result<String> {
        let text = self.expr(e)?;
        Ok(match e {
            CExpr::Or(_) | CExpr::And(_) | CExpr::Cmp(..) | CExpr::In(..) | CExpr::Arith(..) => {
                format!("({text})")
            }
            _ => text,
        })
    }

    fn expr(&self, e: &CExpr) -> Result<String> {
        Ok(match e {
            CExpr::Var(s) => self.var(*s),
            CExpr::Const(t) => self.constant(*t)?,
            CExpr::Or(es) => self.list(es, " || ")?,
            CExpr::And(es) => self.list(es, " && ")?,
            CExpr::Not(e) => format!("!{}", self.operand(e)?),
            CExpr::Neg(e) => format!("-{}", self.operand(e)?),
            CExpr::Plus(e) => format!("+{}", self.operand(e)?),
            CExpr::Cmp(op, a, b) => {
                let op = match op {
                    CmpOp::Eq => "=",
                    CmpOp::Ne => "!=",
                    CmpOp::Lt => "<",
                    CmpOp::Gt => ">",
                    CmpOp::Le => "<=",
                    CmpOp::Ge => ">=",
                };
                format!("{} {op} {}", self.operand(a)?, self.operand(b)?)
            }
            CExpr::In(e, list, negated) => {
                let mut items = Vec::new();
                for m in list {
                    items.push(match m {
                        Member::Expr(e) => self.operand(e)?,
                        Member::Constants(_) => "...".into(),
                    });
                }
                let not = if *negated { "NOT " } else { "" };
                format!("{} {not}IN ({})", self.operand(e)?, items.join(", "))
            }
            CExpr::Arith(e, rest) => {
                let mut text = self.operand(e)?;
                for (op, e) in rest {
                    let op = match op {
                        ArithOp::Add => "+",
                        ArithOp::Sub => "-",
                        ArithOp::Mul => "*",
                        ArithOp::Div => "/",
                    };
                    text += &format!(" {op} {}", self.operand(e)?);
                }
                text
            }
            CExpr::Bound(s) => format!("BOUND({})", self.var(*s)),
            CExpr::Builtin(f, args) => {
                format!("{}({})", f.name(), self.list(args, ", ")?)
            }
            CExpr::Cast(to, e) => format!("{}({})", self.iri(to), self.expr(e)?),
            CExpr::Unknown => "an unknown function".into(),
            CExpr::Exists(e) if e.negated => "NOT EXISTS".into(),
            CExpr::Exists(_) => "EXISTS".into(),
        })
    }
}

/// The variables of the atoms that solutions with these variables bind in this way.
fn shared(vars: &Vars, atoms: &[Atom], how: Known) -> Vec<Slot> {
    let mut slots = Vec::new();
    for t in atoms.iter().flat_map(Atom::terms) {
        if let PTerm::Var(s) = t
            && vars.known[s] == how
            && !slots.contains(&s)
        {
            slots.push(s);
        }
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdf::{Format, ParseOptions, parse};

    #[test]
    fn explain_keeps_nothing_in_the_snapshot() {
        let text = "<http://ex/a> <http://ex/p> <http://ex/b> .";
        let s = parse(text, Format::NTriples, &ParseOptions::default(), "v1").unwrap();
        let (q, options) = ("SELECT * { ?s <http://ex/p> ?o }", QueryOptions::default());
        let explained = |run| explain(&s, q, &options, run).unwrap();
        let (plan, counted) = (explained(false), explained(true));
        assert!(s.inner.sparql.get().is_none());
        crate::sparql::query(&s, q, &options).unwrap();
        assert!(s.inner.sparql.get().is_some());
        assert_eq!((explained(false), explained(true)), (plan, counted));
    }
}
