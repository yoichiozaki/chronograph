//! Queries with pre-bound variables, as SHACL-SPARQL runs them: one query for many nodes, where
//! `$this`, `$value` and the parameters of a constraint component have their values before the
//! evaluation (appendix A of the Shapes Constraint Language).
//!
//! The recommendation defines pre-binding by *values insertion*: every basic graph pattern and path
//! of the query is joined with the table of the given values. An enclosing solution does the same to
//! the pattern of an `EXISTS` (`Eval::subst`), and that needs no change of the query, so one plan
//! serves every node. The two differ only for a path of length zero from a term that the graph does
//! not have, since a variable stands for the nodes of the graph alone. For such a term the table is
//! inserted.
//!
//! The solutions of a query depend on the triples that match its patterns and on nothing else:
//! where an order of solutions matters (`LIMIT`, `OFFSET`, and aggregates such as `SAMPLE`), it is
//! made one of their terms, because the order of evaluation follows from the size of the data. So
//! [`Prebound::reads`] can tell which changes of the data matter for which node.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use super::algebra::{self, Output, Plan, Slot, Translator};
use super::ast::{
    self, AggFunc, Builtin, Elem, Expr, Form, Group, OrderCondition, Pred, Query, TermPat,
    TriplePattern, Values, Var,
};
use super::eval::{Dataset, Eval, Random, Settings};
use super::store::{GraphSel, Store, Tid, UNBOUND};
use super::{empty_snapshot, parser, unbox};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::{Graphs, Iri, Term};
use crate::shacl::Path;

/// The variable that stands for the path of a property shape in the position of a predicate.
const PATH: &str = "PATH";
/// The optional pre-bound variables of the recommendation, which this engine does not support: a
/// query that names them is an error.
const UNSUPPORTED: [&str; 2] = ["shapesGraph", "currentShape"];

/// The form a query must have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Select,
    Ask,
}

/// A checked query and its pre-bound variables.
#[derive(Clone, Debug)]
pub(crate) struct Prebound {
    /// What it was made from.
    source: (String, Option<Path>),
    query: Query,
    given: Vec<Var>,
    /// The pre-bound variables at an end of a path that may have length zero.
    loose: Vec<Var>,
}

impl PartialEq for Prebound {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source && self.given == other.given
    }
}

/// A part of a query, for [`walk_query`].
enum Part<'a> {
    Query(&'a mut Query),
    Group(&'a mut Group),
    Expr(&'a mut Expr),
}

/// Calls `f` with the query and every group, subquery and expression in it, outer ones first.
fn walk_query(q: &mut Query, f: &mut dyn FnMut(Part<'_>)) {
    f(Part::Query(q));
    walk_group(&mut q.pattern, f);
    if let Form::Select {
        projection: Some(items),
        ..
    } = &mut q.form
    {
        for e in items.iter_mut().filter_map(|item| item.expr.as_mut()) {
            walk_expr(e, f);
        }
    }
    let grouped = q.group_by.iter_mut().map(|(e, _)| e);
    let having = q.having.iter_mut().map(|(e, _)| e);
    let ordered = q.order_by.iter_mut().map(|o| &mut o.expr);
    for e in grouped.chain(having).chain(ordered) {
        walk_expr(e, f);
    }
}

fn walk_group(g: &mut Group, f: &mut dyn FnMut(Part<'_>)) {
    f(Part::Group(g));
    let elems = match g {
        Group::SubSelect(q) => return walk_query(q, f),
        Group::Elems(elems) => elems,
    };
    for e in elems {
        match e {
            Elem::Filter(e) | Elem::Bind(e, ..) => walk_expr(e, f),
            Elem::Optional(g)
            | Elem::Minus(g)
            | Elem::Graph(_, g)
            | Elem::Service { group: g, .. } => walk_group(g, f),
            Elem::Union(groups) => groups.iter_mut().for_each(|g| walk_group(g, f)),
            Elem::Triples(_) | Elem::Values(_) => {}
        }
    }
}

fn walk_expr(e: &mut Expr, f: &mut dyn FnMut(Part<'_>)) {
    f(Part::Expr(e));
    match e {
        Expr::Or(args) | Expr::And(args) | Expr::Builtin(_, args) | Expr::Function(_, args) => {
            args.iter_mut().for_each(|a| walk_expr(a, f));
        }
        Expr::Not(a) | Expr::Neg(a) | Expr::Plus(a) => walk_expr(a, f),
        Expr::Cmp(_, a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        Expr::In(a, list, _) => {
            walk_expr(a, f);
            list.iter_mut().for_each(|a| walk_expr(a, f));
        }
        Expr::Arith(a, rest) => {
            walk_expr(a, f);
            rest.iter_mut().for_each(|(_, a)| walk_expr(a, f));
        }
        Expr::Exists(g, _) => walk_group(g, f),
        Expr::Aggregate(a) => a.expr.iter_mut().for_each(|a| walk_expr(a, f)),
        Expr::Var(_) | Expr::Term(_) | Expr::Bound(_) => {}
    }
}

/// The variables that a query makes visible around it.
fn projected(q: &Query) -> Vec<Var> {
    match &q.form {
        Form::Select {
            projection: Some(items),
            ..
        } => items.iter().map(|item| item.var.clone()).collect(),
        _ => visible(&q.pattern),
    }
}

/// The variables in scope in a pattern, without the hidden ones of blank nodes.
fn visible(g: &Group) -> Vec<Var> {
    let mut vars = algebra::scope_vars_group(g);
    vars.retain(|v| !v.starts_with("_:"));
    vars
}

/// The path in the syntax of SPARQL.
fn sparql_path(path: &Path) -> ast::Path {
    let all = |items: &[Path]| items.iter().map(sparql_path).collect();
    let boxed = |inner: &Path| Box::new(sparql_path(inner));
    match path {
        Path::Predicate(p) => ast::Path::Iri(Iri::unchecked(p.clone())),
        Path::Inverse(p) => ast::Path::Inverse(boxed(p)),
        Path::Sequence(items) => ast::Path::Sequence(all(items)),
        Path::Alternative(items) => ast::Path::Alternative(all(items)),
        Path::ZeroOrMore(p) => ast::Path::ZeroOrMore(boxed(p)),
        Path::OneOrMore(p) => ast::Path::OneOrMore(boxed(p)),
        Path::ZeroOrOne(p) => ast::Path::ZeroOrOne(boxed(p)),
    }
}

/// The inverse of [`sparql_path`]; `None` for a path with a negated property set.
fn shacl_path(path: &ast::Path) -> Option<Path> {
    let all = |items: &[ast::Path]| items.iter().map(shacl_path).collect::<Option<_>>();
    let boxed = |inner: &ast::Path| shacl_path(inner).map(Box::new);
    Some(match path {
        ast::Path::Iri(p) => Path::Predicate(p.as_arc().clone()),
        ast::Path::Inverse(p) => Path::Inverse(boxed(p)?),
        ast::Path::Sequence(items) => Path::Sequence(all(items)?),
        ast::Path::Alternative(items) => Path::Alternative(all(items)?),
        ast::Path::ZeroOrMore(p) => Path::ZeroOrMore(boxed(p)?),
        ast::Path::OneOrMore(p) => Path::OneOrMore(boxed(p)?),
        ast::Path::ZeroOrOne(p) => Path::ZeroOrOne(boxed(p)?),
        ast::Path::Negated(_) => return None,
    })
}

/// Whether the path leads from every node to itself.
fn may_be_empty(path: &ast::Path) -> bool {
    match path {
        ast::Path::Iri(_) | ast::Path::Negated(_) => false,
        ast::Path::Inverse(p) | ast::Path::OneOrMore(p) => may_be_empty(p),
        ast::Path::ZeroOrMore(_) | ast::Path::ZeroOrOne(_) => true,
        ast::Path::Sequence(items) => items.iter().all(may_be_empty),
        ast::Path::Alternative(items) => items.iter().any(may_be_empty),
    }
}

/// Puts `path` where `$PATH` is a predicate.
fn substitute_path(q: &mut Query, path: &ast::Path) {
    walk_query(q, &mut |part| {
        let Part::Group(Group::Elems(elems)) = part else {
            return;
        };
        for e in elems {
            let Elem::Triples(triples) = e else { continue };
            for t in triples {
                if matches!(&t.predicate, Pred::Var(v) if &**v == PATH) {
                    t.predicate = Pred::Path(path.clone());
                }
            }
        }
    });
}

/// What the recommendation or this engine does not allow in a query with pre-bound variables.
fn objection(q: &mut Query, given: &[Var]) -> Option<String> {
    let found: RefCell<Option<String>> = RefCell::new(None);
    let object = |why: String| {
        found.borrow_mut().get_or_insert(why);
    };
    let assigns = |v: &Var| {
        if given.contains(v) {
            object(format!("it assigns the pre-bound variable ?{v}"));
        }
    };
    walk_query(q, &mut |part| match part {
        Part::Query(q) => {
            if q.values.is_some() {
                object("it has a VALUES clause".into());
            }
            if let Form::Select {
                projection: Some(items),
                ..
            } = &q.form
            {
                let assigned = items.iter().filter(|item| item.expr.is_some());
                assigned.for_each(|item| assigns(&item.var));
            }
            let named = q.group_by.iter().filter_map(|(_, alias)| alias.as_ref());
            named.for_each(|(v, _)| assigns(v));
        }
        Part::Group(Group::SubSelect(q)) => {
            let visible = projected(q);
            if let Some(v) = given.iter().find(|v| !visible.contains(v)) {
                object(format!(
                    "a subquery does not return the pre-bound variable ?{v}"
                ));
            }
        }
        Part::Group(Group::Elems(elems)) => {
            for e in elems {
                match e {
                    Elem::Minus(_) => object("it has a MINUS clause".into()),
                    Elem::Values(_) => object("it has a VALUES clause".into()),
                    Elem::Service { .. } => object("it has a SERVICE clause".into()),
                    Elem::Bind(_, v, _) => assigns(v),
                    _ => {}
                }
            }
        }
        Part::Expr(Expr::Builtin(b, _)) => {
            let name = match b {
                Builtin::Now => "NOW",
                Builtin::Rand => "RAND",
                Builtin::Uuid => "UUID",
                Builtin::StrUuid => "STRUUID",
                Builtin::Bnode => "BNODE",
                _ => return,
            };
            object(format!(
                "it calls {name}(), and the results of a validation depend on the data alone"
            ));
        }
        Part::Expr(_) => {}
    });
    found.into_inner()
}

/// Orders solutions by their terms where a query depends on their order, so that its result is a
/// function of the solutions alone: `LIMIT` and `OFFSET` choose among solutions with ties of
/// `ORDER BY` broken by the projected variables, and aggregates that are sensitive to the order go
/// through a sorted pattern (sums of floating-point numbers are).
fn settle_order(q: &mut Query) {
    let sliced = q.limit.is_some() || q.offset > 0;
    let mut grouped = !q.group_by.is_empty();
    let mut sensitive = false;
    let mut look = |e: &Expr| {
        e.visit(&mut |e| {
            if let Expr::Aggregate(a) = e {
                grouped = true;
                sensitive |= matches!(
                    a.func,
                    AggFunc::Sum | AggFunc::Avg | AggFunc::Sample | AggFunc::GroupConcat
                );
            }
        });
    };
    if let Form::Select {
        projection: Some(items),
        ..
    } = &q.form
    {
        items
            .iter()
            .filter_map(|i| i.expr.as_ref())
            .for_each(&mut look);
    }
    q.having.iter().for_each(|(e, _)| look(e));
    q.order_by.iter().for_each(|o| look(&o.expr));
    // `ORDER BY` samples the variables that grouping hides.
    sensitive |= grouped && sliced && !q.order_by.is_empty();
    let by = |v: Var| OrderCondition {
        expr: Expr::Var(v),
        descending: false,
    };
    if sliced && matches!(q.form, Form::Select { .. }) {
        let vars = projected(q);
        q.order_by.extend(vars.into_iter().map(by));
    }
    let vars = visible(&q.pattern);
    if sensitive && !vars.is_empty() {
        let pattern = std::mem::replace(&mut q.pattern, Group::Elems(Vec::new()));
        q.pattern = Group::SubSelect(Box::new(Query {
            form: Form::Select {
                distinct: false,
                reduced: false,
                projection: None,
            },
            dataset: None,
            pattern,
            group_by: Vec::new(),
            having: Vec::new(),
            order_by: vars.into_iter().map(by).collect(),
            limit: None,
            offset: 0,
            values: None,
            position: q.position,
            base: q.base.clone(),
        }));
    }
}

/// The names of all variables of a query, in every scope, and those it selects.
type Names = (HashSet<Var>, Vec<Var>);

/// Fails if the query is not valid (scopes, grouping).
fn names(q: &Query) -> Result<Names> {
    let mut store = Store::of_snapshot(&empty_snapshot());
    let mut t = Translator::new(&mut store);
    let plan = algebra::compile_with(&mut t, q).map_err(unbox)?;
    let selected = match plan.output {
        Output::Select(columns) => columns.into_iter().map(|(v, _)| v).collect(),
        _ => Vec::new(),
    };
    Ok((t.names.iter().cloned().collect(), selected))
}

impl Prebound {
    /// Parses and checks a query with the prefixes `prefixes` (names and absolute IRIs) and the
    /// pre-bound variables `given`; `path` is the path of a property shape, for `$PATH`. The error
    /// says what is wrong with the query.
    pub(crate) fn parse(
        text: &str,
        prefixes: &BTreeMap<String, String>,
        kind: Kind,
        given: Vec<Var>,
        path: Option<&Path>,
    ) -> std::result::Result<Prebound, String> {
        let mut full = String::new();
        for (name, iri) in prefixes {
            full.push_str(&format!("PREFIX {name}: <{iri}>\n"));
        }
        let start = full.len();
        full.push_str(text);
        let why = |e: Error| match e {
            Error::QuerySyntax { message, position } => {
                let at = position.saturating_sub(start);
                format!("it is not valid ({message}, at byte {at})")
            }
            other => other.to_string(),
        };
        let mut query = parser::parse_query(&full, None).map_err(why)?;
        match (kind, &query.form) {
            (Kind::Select, Form::Select { .. }) | (Kind::Ask, Form::Ask) => {}
            (Kind::Select, _) => return Err("it is not a SELECT query".into()),
            (Kind::Ask, _) => return Err("it is not an ASK query".into()),
        }
        if query.dataset.is_some() {
            return Err("it has a FROM clause, but it reads the data graph".into());
        }
        // Without a path `$PATH` is an ordinary variable, which may be a predicate all the same.
        let path_of_shape = path.map(sparql_path);
        let mut elsewhere = query.clone();
        let some = ast::Path::Iri(Iri::unchecked("urn:path".into()));
        substitute_path(&mut elsewhere, path_of_shape.as_ref().unwrap_or(&some));
        let (names, selected) = names(&elsewhere).map_err(why)?;
        if names.contains(PATH) {
            return Err("it uses $PATH elsewhere than as the predicate of a triple pattern".into());
        }
        if let Some(v) = UNSUPPORTED.iter().find(|v| names.contains(**v)) {
            return Err(format!(
                "it uses the optional variable ${v}, which is not supported"
            ));
        }
        if kind == Kind::Select && !selected.iter().any(|v| &**v == "this") {
            return Err("it does not select $this".into());
        }
        if let Some(why) = objection(&mut query, &given) {
            return Err(why);
        }
        if let Some(path) = &path_of_shape {
            substitute_path(&mut query, path);
        }
        walk_query(&mut query, &mut |part| {
            if let Part::Query(q) = part {
                settle_order(q);
            }
        });
        let mut loose: BTreeSet<Var> = BTreeSet::new();
        walk_query(&mut query, &mut |part| {
            if let Part::Group(Group::Elems(elems)) = part {
                for t in triples(elems) {
                    loose.extend(open_ends(t).cloned());
                }
            }
        });
        loose.retain(|v| given.contains(v));
        Ok(Prebound {
            source: (full, path.cloned()),
            query,
            given,
            loose: loose.into_iter().collect(),
        })
    }
}

/// The triple patterns of a group, without those of the groups in it.
fn triples(elems: &[Elem]) -> impl Iterator<Item = &TriplePattern> {
    elems.iter().flat_map(|e| match e {
        Elem::Triples(ts) => ts.as_slice(),
        _ => &[],
    })
}

/// The variables that stand for nodes of the graph alone although no triple binds them: the ends of
/// a path that may have length zero, unless a term is at the other end.
fn open_ends(t: &TriplePattern) -> impl Iterator<Item = &Var> {
    let empty = matches!(&t.predicate, Pred::Path(p) if may_be_empty(p));
    let term = |end: &TermPat| matches!(end, TermPat::Term(_));
    let open = empty && !term(&t.subject) && !term(&t.object);
    let ends = [&t.subject, &t.object];
    ends.into_iter()
        .filter(move |_| open)
        .filter_map(TermPat::var)
}

// ----- evaluation -----

/// The answer to a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Boolean(bool),
    /// The variables and, for each solution, the node IDs of their values.
    Solutions(Vec<Var>, Vec<Vec<Option<Arc<str>>>>),
}

/// A query compiled for one version.
struct Prepared {
    plan: Plan,
    given: Vec<(Var, Slot)>,
    /// See [`algebra::Exists::same`].
    same: Vec<(Slot, Slot)>,
}

/// The data graph of one version, for any number of queries and values.
pub(crate) struct Runner {
    store: Store,
    graph: GraphSel,
    /// By the address of the query.
    prepared: HashMap<*const Prebound, Rc<Prepared>>,
    runs: u64,
}

impl Runner {
    /// Queries read the graphs `graphs` of a snapshot that holds RDF as their default graph: the
    /// triples without the annotations of other triples, and no named graphs.
    pub(crate) fn new(snapshot: &Snapshot, graphs: &Graphs) -> Runner {
        let mut store = Store::of_snapshot(snapshot);
        store.leave_out_annotations();
        let mut names: Vec<Option<&str>> = graphs.iter().collect();
        let graph = match (names.len(), names.pop().flatten()) {
            (1, None) => GraphSel::Default,
            (1, Some(g)) => GraphSel::Named(g.into()),
            _ => GraphSel::Union(graphs.iter().map(|g| g.unwrap_or("").into()).collect()),
        };
        Runner {
            store,
            graph,
            prepared: HashMap::new(),
            runs: 0,
        }
    }

    /// The triples matched and the evaluations so far.
    pub(crate) fn work(&self) -> u64 {
        self.store.matched + self.runs
    }

    /// Evaluates `q` with the node IDs `values` for pre-bound variables (one without a value is an
    /// ordinary variable).
    ///
    /// The plan of a query is kept under its address, so a runner must not outlive its queries.
    pub(crate) fn run(&mut self, q: &Prebound, values: &[(Var, Arc<str>)]) -> Result<Answer> {
        self.runs += 1;
        for (v, id) in values {
            if q.loose.contains(v) {
                let t = self.store.intern_id(id);
                if !self.store.in_graph(t, &self.graph)? {
                    return self.run_inserted(q, values);
                }
            }
        }
        let prepared = match self.prepared.get(&std::ptr::from_ref(q)) {
            Some(p) => p.clone(),
            None => {
                let p = Rc::new(self.prepare(q)?);
                self.prepared.insert(std::ptr::from_ref(q), p.clone());
                p
            }
        };
        let mut outer = vec![UNBOUND; prepared.plan.slots];
        for (v, slot) in &prepared.given {
            if let Some((_, id)) = values.iter().find(|(name, _)| name == v) {
                outer[*slot] = self.store.intern_id(id);
            }
        }
        for &(around, inside) in &prepared.same {
            outer[inside] = outer[around];
        }
        self.evaluate(&prepared.plan, outer, &q.query)
    }

    /// [`Runner::run`] to the letter: values insertion.
    pub(crate) fn run_inserted(
        &mut self,
        q: &Prebound,
        values: &[(Var, Arc<str>)],
    ) -> Result<Answer> {
        let mut row = Vec::with_capacity(values.len());
        for (_, id) in values {
            row.push(Some(Term::from_node_id(id)?));
        }
        let table = Values {
            vars: values.iter().map(|(v, _)| v.clone()).collect(),
            rows: vec![row],
        };
        let mut query = q.query.clone();
        walk_query(&mut query, &mut |part| {
            if let Part::Group(Group::Elems(elems)) = part {
                elems.insert(0, Elem::Values(table.clone()));
            }
        });
        let plan = algebra::compile_with(&mut Translator::new(&mut self.store), &query);
        let plan = plan.map_err(unbox)?;
        self.evaluate(&plan, Vec::new(), &query)
    }

    fn prepare(&mut self, q: &Prebound) -> Result<Prepared> {
        let mut t = Translator::new(&mut self.store);
        t.open();
        let plan = algebra::compile_with(&mut t, &q.query).map_err(unbox)?;
        let (given, same) = t.opened(&q.given);
        Ok(Prepared { plan, given, same })
    }

    /// Runs a plan with the values `outer` around it.
    fn evaluate(&mut self, plan: &Plan, outer: Vec<Tid>, q: &Query) -> Result<Answer> {
        let dataset = Dataset {
            default: self.graph.clone(),
            named: None,
        };
        let settings = Settings {
            base: q.base.clone(),
            ..Settings::default()
        };
        let mut random = Random::new(0);
        let mut ev = Eval::new(&mut self.store, plan.slots, dataset, settings, &mut random);
        ev.dataset.named = Some(BTreeSet::new());
        ev.subst = outer;
        let rows = ev.eval(&plan.op).map_err(unbox)?;
        let Output::Select(columns) = &plan.output else {
            return Ok(Answer::Boolean(!rows.is_empty()));
        };
        let value = |t: Tid| t.is_bound().then(|| ev.store.id_arc(t));
        let solutions = rows.iter().map(|row| {
            let terms = columns.iter().map(|(_, s)| value(ev.lookup(row, *s)));
            terms.collect()
        });
        let vars = columns.iter().map(|(v, _)| v.clone()).collect();
        Ok(Answer::Solutions(vars, solutions.collect()))
    }
}

// ----- what an evaluation reads -----

/// Where the value of a pre-bound variable is known from.
#[derive(Clone, Debug)]
pub(crate) enum Origin {
    /// The nodes in a state of the caller's automaton.
    State(u32),
    /// Always this term (its node ID).
    Term(Arc<str>),
}

/// Learns which triples an evaluation can depend on. States stand for sets of nodes, which grow from
/// those of the pre-bound variables along the paths that connect other variables to them.
pub(crate) trait Reads {
    /// The state of the nodes at the ends of `path` from the nodes in state `from`, or at its
    /// starts if `inverse`. The evaluation reads the triples on the way.
    fn follow(&mut self, from: u32, path: &Path, inverse: bool) -> u32;
    /// The state of the nodes that are in one of these states.
    fn merge(&mut self, states: &[u32]) -> u32;
    /// Reads every triple with a node in this state as its subject or object.
    fn around(&mut self, state: u32);
    /// Reads the triples with these terms (`None`: any), wherever they are.
    fn anywhere(&mut self, s: Option<&str>, p: Option<&str>, o: Option<&str>);
}

/// The states of variables.
type Places = HashMap<Var, u32>;

/// What a group binds in each of its solutions, and the states of these variables as far as they
/// are known.
#[derive(Default)]
struct Bound {
    vars: HashSet<Var>,
    places: Places,
}

/// One end of a triple pattern.
enum End {
    /// A node in this state; the flag tells a pre-bound variable.
    At(u32, bool),
    Term(Arc<str>),
    Free(Var),
    /// Something else, which matches a set of terms that is not known.
    Other,
}

/// The analysis of a query, by the algebra that defines it.
///
/// A triple matters only if a solution of the query can use it, in the data before or after a
/// change. In a group all triple patterns must match together, so if `?x` is bound by one of them
/// along a path from `$this`, a triple that another one needs with `?x` matters only for the nodes
/// that have this path to it. The analysis finds such a connection for every pattern it can, and
/// says that the others read their triples anywhere.
struct Analysis<'r> {
    reads: &'r mut dyn Reads,
    /// The variables that have one value in the whole pattern: the pre-bound ones and, inside an
    /// `EXISTS`, those of the solution it is evaluated for.
    given: HashMap<Var, (Origin, bool)>,
}

impl Prebound {
    /// Tells `reads` the triples that an evaluation can depend on, for pre-bound variables with
    /// these origins (one that is missing has no value).
    pub(crate) fn reads(&self, origins: Vec<(Var, Origin)>, reads: &mut dyn Reads) {
        let given = origins.into_iter().map(|(v, o)| (v, (o, true)));
        let mut analysis = Analysis {
            reads,
            given: given.collect(),
        };
        analysis.query(&self.query);
    }
}

/// `places` restricted to `vars`.
fn restrict(places: &Places, vars: &HashSet<Var>) -> Places {
    let known = places.iter().filter(|(v, _)| vars.contains(*v));
    known.map(|(v, s)| (v.clone(), *s)).collect()
}

impl Analysis<'_> {
    fn query(&mut self, q: &Query) -> Bound {
        let mut bound = self.group(&q.pattern, &Places::new(), false);
        let none = Places::new();
        let mut plain: HashSet<Var> = HashSet::new();
        match &q.form {
            Form::Select {
                projection: Some(items),
                ..
            } => {
                for item in items {
                    match &item.expr {
                        Some(e) => self.expr(e, &none),
                        None => {
                            plain.insert(item.var.clone());
                        }
                    }
                }
            }
            _ => plain = bound.vars.clone(),
        }
        let grouped = q.group_by.iter().map(|(e, _)| e);
        let having = q.having.iter().map(|(e, _)| e);
        let ordered = q.order_by.iter().map(|o| &o.expr);
        for e in grouped.chain(having).chain(ordered) {
            self.expr(e, &none);
        }
        // A variable that is projected as it is has the values of the pattern, also as a group key.
        bound.vars.retain(|v| plain.contains(v));
        bound.places = restrict(&bound.places, &bound.vars);
        bound
    }

    /// The analysis of a group whose solutions are joined with solutions that bind the variables of
    /// `outer`. As the pattern of an `OPTIONAL` its filters see these too.
    fn group(&mut self, g: &Group, outer: &Places, optional: bool) -> Bound {
        let elems = match g {
            Group::SubSelect(q) => return self.query(q),
            Group::Elems(elems) => elems,
        };
        let mut places = outer.clone();
        let mut open: Vec<&TriplePattern> = triples(elems).collect();
        self.connect(&mut open, &mut places);
        let mut vars: HashSet<Var> = HashSet::new();
        for e in elems {
            match e {
                Elem::Triples(ts) => {
                    for t in ts {
                        let ends = [&t.subject, &t.object].into_iter();
                        vars.extend(ends.filter_map(|end| end.var().cloned()));
                        if let Pred::Var(v) = &t.predicate {
                            vars.insert(v.clone());
                        }
                    }
                }
                // What it finds can only extend a solution of the elements before it. It must not
                // rely on later ones: they reject a solution that it extends in the wrong way.
                Elem::Optional(g) => {
                    let left = restrict(&places, &vars);
                    self.group(g, &left, true);
                }
                Elem::Union(groups) => {
                    let mut branches = Vec::with_capacity(groups.len());
                    for g in groups {
                        branches.push(self.group(g, &places, false));
                    }
                    let mut all = branches[0].vars.clone();
                    all.retain(|v| branches.iter().all(|b| b.vars.contains(v)));
                    for v in &all {
                        let states: Option<Vec<u32>> =
                            branches.iter().map(|b| b.places.get(v).copied()).collect();
                        if let Some(states) = states
                            && !places.contains_key(v)
                        {
                            let state = match states[..] {
                                [one] => one,
                                _ => self.reads.merge(&states),
                            };
                            places.insert(v.clone(), state);
                        }
                    }
                    vars.extend(all);
                    self.connect(&mut open, &mut places);
                }
                Elem::Bind(e, ..) => self.expr(e, &restrict(&places, &vars)),
                // There are no named graphs, and the other elements are not allowed.
                Elem::Graph(..)
                | Elem::Filter(_)
                | Elem::Minus(_)
                | Elem::Service { .. }
                | Elem::Values(_) => {}
            }
        }
        for t in open {
            self.unconnected(t);
        }
        let places = restrict(&places, &vars);
        let mut seen = places.clone();
        if optional {
            for (v, state) in outer {
                seen.entry(v.clone()).or_insert(*state);
            }
        }
        for e in elems {
            if let Elem::Filter(e) = e {
                self.expr(e, &seen);
            }
        }
        Bound { vars, places }
    }

    /// The patterns of the `EXISTS` in an expression that is evaluated for solutions with these
    /// variables.
    fn expr(&mut self, e: &Expr, places: &Places) {
        let mut patterns: Vec<&Group> = Vec::new();
        let mut arguments: Vec<&Expr> = Vec::new();
        collect(e, &mut patterns, &mut arguments);
        while let Some(e) = arguments.pop() {
            collect(e, &mut patterns, &mut arguments);
        }
        for g in patterns {
            let before = self.given.clone();
            for (v, state) in places {
                let known = (Origin::State(*state), false);
                self.given.entry(v.clone()).or_insert(known);
            }
            self.group(g, &Places::new(), false);
            self.given = before;
        }
    }

    fn end(&self, t: &TermPat, places: &Places) -> End {
        match t {
            TermPat::Var(v) => match (self.given.get(v), places.get(v)) {
                (Some((Origin::State(q), prebound)), _) => End::At(*q, *prebound),
                (Some((Origin::Term(id), _)), _) => End::Term(id.clone()),
                (None, Some(q)) => End::At(*q, false),
                (None, None) => End::Free(v.clone()),
            },
            TermPat::Term(t) => End::Term(t.to_node_id().into()),
            _ => End::Other,
        }
    }

    /// Follows the patterns of `open` that have a known end, as long as there are any, and removes
    /// them. The variables at their other ends become known.
    fn connect(&mut self, open: &mut Vec<&TriplePattern>, places: &mut Places) {
        while let Some(i) = open.iter().position(|t| {
            let known = |end: &TermPat| matches!(self.end(end, places), End::At(..));
            (known(&t.subject) || known(&t.object)) && !has_nested_negation(&t.predicate)
        }) {
            let t = open.remove(i);
            let (s, o) = (self.end(&t.subject, places), self.end(&t.object, places));
            self.lone_terms(t, &s, &o);
            let (from, other, inverse) = match (s, o) {
                (End::At(q, _), o) => (q, o, false),
                (s, End::At(q, _)) => (q, s, true),
                _ => unreachable!("one end is known"),
            };
            let path = match &t.predicate {
                Pred::Path(p) => shacl_path(p),
                Pred::Var(_) => None,
            };
            let Some(path) = path else {
                // Any predicate, or those that are not in a set.
                self.reads.around(from);
                continue;
            };
            let to = self.reads.follow(from, &path, inverse);
            if let End::Free(v) = other {
                places.insert(v, to);
            }
        }
    }

    /// Whether a pre-bound term is in the graph at all can matter for a path of length zero.
    fn lone_terms(&mut self, t: &TriplePattern, s: &End, o: &End) {
        if open_ends(t).next().is_none() {
            return;
        }
        for (end, pattern) in [(s, &t.subject), (o, &t.object)] {
            match end {
                End::At(q, true) => self.reads.around(*q),
                End::Term(id) if pattern.var().is_some() => {
                    self.reads.anywhere(Some(id), None, None);
                    self.reads.anywhere(None, None, Some(id));
                }
                _ => {}
            }
        }
    }

    /// A pattern that no path connects to a pre-bound variable.
    fn unconnected(&mut self, t: &TriplePattern) {
        let none = Places::new();
        let (s, o) = (self.end(&t.subject, &none), self.end(&t.object, &none));
        self.lone_terms(t, &s, &o);
        let term = |end: &End| match end {
            End::Term(id) => Some(id.clone()),
            _ => None,
        };
        let (s, o) = (term(&s), term(&o));
        let (s, o) = (s.as_deref(), o.as_deref());
        match &t.predicate {
            Pred::Var(_) => self.reads.anywhere(s, None, o),
            Pred::Path(ast::Path::Iri(p)) => self.reads.anywhere(s, Some(p.as_str()), o),
            Pred::Path(p) => {
                // Between two variables a path of length zero matches every node of the graph.
                if s.is_none() && o.is_none() && may_be_empty(p) {
                    self.reads.anywhere(None, None, None);
                }
                self.steps(p);
            }
        }
    }

    /// Every triple that a step of the path matches.
    fn steps(&mut self, path: &ast::Path) {
        match path {
            ast::Path::Iri(p) => self.reads.anywhere(None, Some(p.as_str()), None),
            ast::Path::Inverse(p)
            | ast::Path::ZeroOrMore(p)
            | ast::Path::OneOrMore(p)
            | ast::Path::ZeroOrOne(p) => self.steps(p),
            ast::Path::Sequence(items) | ast::Path::Alternative(items) => {
                items.iter().for_each(|p| self.steps(p));
            }
            ast::Path::Negated(_) => self.reads.anywhere(None, None, None),
        }
    }
}

/// Whether a path has a negated property set but is not one itself: what it reads after such a step
/// is not known.
fn has_nested_negation(p: &Pred) -> bool {
    match p {
        Pred::Var(_) | Pred::Path(ast::Path::Negated(_)) => false,
        Pred::Path(p) => shacl_path(p).is_none(),
    }
}

/// The patterns of `EXISTS` in an expression and the arguments of its aggregates.
fn collect<'e>(e: &'e Expr, patterns: &mut Vec<&'e Group>, arguments: &mut Vec<&'e Expr>) {
    let mut stack = vec![e];
    while let Some(e) = stack.pop() {
        match e {
            Expr::Exists(g, _) => patterns.push(g),
            Expr::Aggregate(a) => arguments.extend(&a.expr),
            Expr::Or(args) | Expr::And(args) | Expr::Builtin(_, args) | Expr::Function(_, args) => {
                stack.extend(args);
            }
            Expr::Not(a) | Expr::Neg(a) | Expr::Plus(a) => stack.push(a),
            Expr::Cmp(_, a, b) => stack.extend([&**a, &**b]),
            Expr::In(a, list, _) => {
                stack.push(a);
                stack.extend(list);
            }
            Expr::Arith(a, rest) => {
                stack.push(a);
                stack.extend(rest.iter().map(|(_, a)| a));
            }
            Expr::Var(_) | Expr::Term(_) | Expr::Bound(_) => {}
        }
    }
}
