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
use super::store::{GraphSel, Store, Tid, UNBOUND, term_of};
use super::{empty_snapshot, parser, unbox};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::{Graphs, Iri};
use crate::shacl::Path;

/// The variable that stands for the path of a property shape in the position of a predicate.
const PATH: &str = "PATH";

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
    /// The pre-bound variables whose value must be in the graph for some path of length zero.
    loose: Vec<Var>,
    /// The predicates of the triples that a plan may read (`None`: any).
    pub(crate) predicates: Option<BTreeSet<Arc<str>>>,
    /// How many triple terms its expressions make: each one can be around the others. (Those of its
    /// patterns are in the data.)
    pub(crate) triple_terms: usize,
    /// The most levels of triple terms that a constant in it has.
    pub(crate) nesting: usize,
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

/// Whether it matters for the empty matches of a path if the node at its ends is in the graph.
/// Between two variables it does, since a variable stands for the nodes of the graph alone; a term
/// matches itself wherever it is (section 18.4 of SPARQL). The steps of a sequence meet in
/// variables that nobody has written. `start` and `end` tell whether there is a term at the ends.
fn asks_for_node(path: &ast::Path, start: bool, end: bool) -> bool {
    match path {
        ast::Path::Iri(_) | ast::Path::Negated(_) => false,
        ast::Path::Inverse(p) => asks_for_node(p, end, start),
        ast::Path::ZeroOrMore(_) | ast::Path::ZeroOrOne(_) => !start && !end,
        // From a term the inner path is followed to a variable.
        ast::Path::OneOrMore(p) => {
            may_be_empty(p) && (!start && !end || asks_for_node(p, true, false))
        }
        ast::Path::Sequence(items) => {
            let mut steps = items.iter().enumerate();
            may_be_empty(path)
                && steps
                    .any(|(i, p)| asks_for_node(p, start && i == 0, end && i + 1 == items.len()))
        }
        ast::Path::Alternative(items) => items.iter().any(|p| asks_for_node(p, start, end)),
    }
}

/// Adds the predicates of the triples that finding the matches of a path may read, `false` for any. (A
/// step that may be empty can ask whether a node has a triple at all.)
fn steps_of(path: &ast::Path, out: &mut BTreeSet<Arc<str>>) -> bool {
    match path {
        ast::Path::Iri(p) => {
            out.insert(p.as_arc().clone());
            true
        }
        ast::Path::Inverse(p) | ast::Path::OneOrMore(p) => steps_of(p, out),
        ast::Path::Sequence(items) | ast::Path::Alternative(items) => {
            items.iter().all(|p| steps_of(p, out))
        }
        ast::Path::ZeroOrMore(_) | ast::Path::ZeroOrOne(_) | ast::Path::Negated(_) => false,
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
    pub(crate) fn binds(&self, name: &str) -> bool {
        self.given.iter().any(|v| &**v == name)
    }

    /// Parses and checks a query with the prefixes `prefixes` (names and absolute IRIs) and the
    /// pre-bound variables `given`; `path` is the path of a property shape, for `$PATH`. The error
    /// says what is wrong with the query.
    pub(crate) fn parse(
        text: &str,
        prefixes: &BTreeMap<String, String>,
        kind: Kind,
        mut given: Vec<Var>,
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
        for name in ["currentShape", "shapesGraph"] {
            if names.contains(name) {
                given.push(name.into());
            }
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
        let mut predicates = Some(BTreeSet::new());
        let (mut made, mut nesting) = (0, 0);
        walk_query(&mut query, &mut |part| match part {
            Part::Group(Group::Elems(elems)) => {
                for t in triples(elems) {
                    let ends = [&t.subject, &t.object];
                    if asks_for_ends(t) {
                        loose.extend(ends.into_iter().filter_map(TermPat::var).cloned());
                    }
                    predicates = predicates.take().and_then(|mut all| {
                        let known = matches!(&t.predicate, Pred::Path(p) if steps_of(p, &mut all));
                        known.then_some(all)
                    });
                    nesting = ends.iter().map(|t| t.nesting()).fold(nesting, usize::max);
                }
            }
            Part::Expr(Expr::Builtin(Builtin::Triple, _)) => made += 1,
            Part::Expr(Expr::Term(t)) => nesting = nesting.max(t.nesting()),
            _ => {}
        });
        loose.retain(|v| given.contains(v));
        Ok(Prebound {
            source: (full, path.cloned()),
            query,
            given,
            loose: loose.into_iter().collect(),
            predicates,
            triple_terms: made,
            nesting,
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

/// [`asks_for_node`] for a triple pattern. A pre-bound variable is a variable here.
fn asks_for_ends(t: &TriplePattern) -> bool {
    let term = |end: &TermPat| matches!(end, TermPat::Term(_));
    matches!(&t.predicate, Pred::Path(p) if asks_for_node(p, term(&t.subject), term(&t.object)))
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
    max_solutions: Option<u64>,
}

impl Runner {
    pub(crate) fn set_shapes(&mut self, graph: crate::shacl::QueriedShapes) {
        self.store.shapes = Some(Box::new(graph));
    }

    /// Queries read the graphs `graphs` of a snapshot that holds RDF as their default graph: the
    /// triples without the annotations of other triples.
    pub(crate) fn new(snapshot: &Snapshot, graphs: &Graphs) -> Runner {
        let mut store = Store::of_snapshot(snapshot);
        store.leave_out_annotations();
        // A named graph of the data is a union of one: `Named` is for the shapes graph, which can have
        // the same name.
        let graph = match GraphSel::of(graphs) {
            GraphSel::Named(_) => GraphSel::Union(graphs.clone()),
            other => other,
        };
        Runner {
            store,
            graph,
            prepared: HashMap::new(),
            runs: 0,
            max_solutions: None,
        }
    }

    pub(crate) fn set_max_solutions(&mut self, max_solutions: Option<u64>) {
        self.max_solutions = max_solutions;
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
                if q.binds("shapesGraph") || !self.store.in_graph(t, &self.graph)? {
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
        self.evaluate(&prepared.plan, outer, q)
    }

    /// [`Runner::run`] to the letter: values insertion.
    pub(crate) fn run_inserted(
        &mut self,
        q: &Prebound,
        values: &[(Var, Arc<str>)],
    ) -> Result<Answer> {
        let mut row = Vec::with_capacity(values.len());
        for (_, id) in values {
            row.push(Some(term_of(id)?));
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
        self.evaluate(&plan, Vec::new(), q)
    }

    fn prepare(&mut self, q: &Prebound) -> Result<Prepared> {
        let mut t = Translator::new(&mut self.store);
        t.open();
        let plan = algebra::compile_with(&mut t, &q.query).map_err(unbox)?;
        let (given, same) = t.opened(&q.given);
        Ok(Prepared { plan, given, same })
    }

    /// Runs a plan with the values `outer` around it.
    fn evaluate(&mut self, plan: &Plan, outer: Vec<Tid>, q: &Prebound) -> Result<Answer> {
        let dataset = Dataset {
            default: self.graph.clone(),
            named: None,
        };
        let settings = Settings {
            base: q.query.base.clone(),
            exact_order: true,
            max_solutions: self.max_solutions,
            ..Settings::default()
        };
        let mut random = Random::new(0);
        let mut ev = Eval::new(&mut self.store, plan.slots, dataset, settings, &mut random);
        if !q.binds("shapesGraph") {
            ev.dataset.named = Some(BTreeSet::new());
        }
        ev.subst = outer;
        let mut solutions = ev.solutions(&plan.op);
        let Output::Select(columns) = &plan.output else {
            return Ok(Answer::Boolean(solutions.any(&mut ev).map_err(unbox)?));
        };
        let rows = solutions.rest(&mut ev).map_err(unbox)?;
        let value = |t: Tid| t.is_bound().then(|| ev.store.id_arc(t));
        let solutions = rows.iter().map(|row| {
            ev.store.tick();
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
                // The only named graph is fixed at compilation.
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

    /// Whether the term at the ends of a path of length zero is in the graph at all. Both ends have the
    /// same one, so it is enough to ask for one of them, and a variable that a path from a pre-bound
    /// one leads to has only nodes of the graph.
    fn lone_terms(&mut self, t: &TriplePattern, s: &End, o: &End) {
        if !asks_for_ends(t) {
            return;
        }
        match (s, o) {
            (End::At(q, true), _) | (_, End::At(q, true)) => self.reads.around(*q),
            (End::At(..), _) | (_, End::At(..)) => {}
            (End::Term(id), _) | (_, End::Term(id)) => {
                self.reads.anywhere(Some(id), None, None);
                self.reads.anywhere(None, None, Some(id));
            }
            // It can be any node (see `unconnected`).
            _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;
    use crate::rdf::{self, Format, ParseOptions, Term};
    use crate::shacl::{Shapes, Validator};
    use crate::sparql::{self, QueryOptions};
    use crate::tests::ONE_IN;
    use crate::{Graph, UpdateMode, UpdatePolicy};

    const EX: &str = "http://ex/";

    fn prefixes() -> BTreeMap<String, String> {
        BTreeMap::from([(String::new(), EX.to_string())])
    }

    /// Random queries over the data of [`triples_of`].
    struct Queries {
        rng: Rng,
        names: usize,
        /// Other variables with values, and `$PATH`.
        given: &'static [&'static str],
        path: bool,
        /// Whether there are triple terms.
        terms: bool,
    }

    impl Queries {
        fn pick(&mut self, of: &[&'static str]) -> &'static str {
            of[self.rng.below(of.len() as u64) as usize]
        }

        fn percent(&mut self, n: u64) -> bool {
            self.rng.below(100) < n
        }

        fn variable(&mut self) -> &'static str {
            if !self.given.is_empty() && self.percent(25) {
                return self.pick(self.given);
            }
            self.pick(&["$this", "$this", "?value", "?value", "?x", "?y"])
        }

        fn term(&mut self, object: bool) -> String {
            match self.rng.below(10) {
                0 if object => self.pick(&["1", "2", "0.5", "1e0"]).into(),
                0 | 1 => format!(":n{}", self.rng.below(5)),
                _ => self.variable().into(),
            }
        }

        /// Patterns with a triple term: written out, reified or as an annotation, made or taken apart
        /// by functions, or at the end of a path that can have length zero.
        fn statement(&mut self) -> String {
            // Mostly free, so that they match something.
            let s = self.pick(&["$this", "$this", "?value", "?x", ":n1"]);
            let o = match self.rng.below(5) {
                0 => self.term(true),
                _ => self.pick(&["?value", "?value", "?y", "$this"]).into(),
            };
            let p = self.pick(&[":p", "?path", "?path"]);
            let x = self.pick(&["?s1", "?s2", "?x", "$this", ":n0"]);
            let v = self.variable();
            self.names += 1;
            let n = self.names;
            match self.rng.below(10) {
                0 | 1 => format!("{x} :says <<( {s} {p} {o} )>> . "),
                2 => format!("{x} :says <<( {v} :p <<( {s} {p} {o} )>> )>> . "),
                3 => format!("<< {s} {p} {o} >> :r {v} . "),
                4 => format!("<< {s} {p} {o} ~ {x} >> :r {v} . "),
                5 => format!("{s} {p} {o} {{| :r {v} |}} . "),
                6 => format!("BIND(TRIPLE({s}, :p, {o}) AS ?t{n}) {x} :says ?t{n} . "),
                7 => {
                    let path = self.pick(&["^:says?", ":r?", ":r*/^:says?"]);
                    format!("<<( {s} {p} {o} )>> {path} {x} . ")
                }
                8 => format!("{x} (:says|:p)? <<( {s} :p {o} )>> . "),
                _ => {
                    let part = self.pick(&["SUBJECT", "OBJECT"]);
                    format!("{x} :says ?t{n} . BIND({part}(?t{n}) AS ?b{n}) ?b{n} :q {v} . ")
                }
            }
        }

        fn triple(&mut self) -> String {
            if self.terms && self.percent(60) {
                return self.statement();
            }
            let paths = [
                "^:p",
                ":p/:q",
                ":p|^:r",
                ":p*",
                "(:p|:q)+",
                ":r?",
                "^(:p/:q?)",
                "!:p",
                "!(:p|^:q)",
                "(!:p)*",
                ":p?/:q*",
            ];
            let predicate = match self.rng.below(12) {
                0 => "?path",
                1..=3 => self.pick(&paths),
                4 | 5 if self.path => "$PATH",
                _ => self.pick(&[":p", ":q", ":r"]),
            };
            let (s, o) = (self.term(false), self.term(true));
            format!("{s} {predicate} {o} . ")
        }

        fn expression(&mut self, depth: usize) -> String {
            let (v, w) = (self.variable(), self.variable());
            if self.terms && self.percent(20) {
                return format!("isTRIPLE({v}) || SUBJECT({w}) = {v}");
            }
            match self.rng.below(9) {
                0 => format!("{v} = {w}"),
                1 => format!("{v} != {w}"),
                2 => format!("BOUND({v})"),
                3 => format!("isIRI({v}) || {w} = 1"),
                4 => format!("{v} >= 1"),
                5 => format!("COALESCE({v}, 1) < 2"),
                _ if depth == 0 => format!("!BOUND({v})"),
                n => {
                    let not = if n == 6 { "NOT " } else { "" };
                    format!("{not}EXISTS {}", self.group(depth - 1))
                }
            }
        }

        fn group(&mut self, depth: usize) -> String {
            let mut out = String::from("{ ");
            for _ in 0..1 + self.rng.below(3) {
                let choice = if depth == 0 { 0 } else { self.rng.below(14) };
                let next = match choice {
                    0..=5 => self.triple(),
                    6 | 7 => format!("OPTIONAL {} ", self.group(depth - 1)),
                    8 => {
                        let (a, b) = (self.group(depth - 1), self.group(depth - 1));
                        format!("{a} UNION {b} ")
                    }
                    9 | 10 => format!("FILTER({}) ", self.expression(depth)),
                    11 => {
                        self.names += 1;
                        let (n, v) = (self.names, self.variable());
                        // A name that the pattern after it can bind as well.
                        let e = self.expression(depth);
                        format!("BIND(IF({e}, {v}, 1) AS ?b{n}) ?b{n} :q ?y . ")
                    }
                    12 => format!("{{ {} }} ", self.select(depth - 1, false)),
                    _ => format!("{} ", self.group(depth - 1)),
                };
                out.push_str(&next);
            }
            out + "} "
        }

        /// A query or a subquery, which returns every variable that has a value.
        fn select(&mut self, depth: usize, top: bool) -> String {
            self.names += 1;
            let name = format!("?a{}", self.names);
            let given = if top {
                String::new()
            } else {
                self.given.join(" ")
            };
            let out = if top { "?value" } else { "?x" };
            let mut group = self.group(depth);
            match self.rng.below(6) {
                0 | 1 => {
                    let over = [
                        "COUNT(?x)",
                        "COUNT(*)",
                        "SUM(?x)",
                        "SUM(?x)",
                        "AVG(?x)",
                        "MIN(?x)",
                        "MAX(?x)",
                        "SAMPLE(?x)",
                        "GROUP_CONCAT(STR(?x))",
                    ];
                    let over = self.pick(&over);
                    let name = if top { "?value" } else { &name };
                    if top {
                        group = group.replace("?value", "?z");
                    }
                    let having = match self.rng.below(3) {
                        0 => "HAVING(COUNT(?x) > 1)".to_string(),
                        1 if top => format!("HAVING({})", {
                            let e = self.group(0).replace("?value", "?z");
                            format!("EXISTS {e}")
                        }),
                        _ => String::new(),
                    };
                    format!(
                        "SELECT $this {given} ({over} AS {name}) {group} GROUP BY $this {given} {having}"
                    )
                }
                2 => {
                    let order = self.pick(&["", "ORDER BY ?y", "ORDER BY DESC(?x)"]);
                    let n = self.rng.below(3);
                    let distinct = self.pick(&["", "DISTINCT"]);
                    format!(
                        "SELECT {distinct} $this {given} {out} {group} {order} LIMIT 2 OFFSET {n}"
                    )
                }
                _ => {
                    let more = if top { "?path" } else { "" };
                    let distinct = self.pick(&["", "DISTINCT"]);
                    format!("SELECT {distinct} $this {given} {out} {more} {group}")
                }
            }
        }
    }

    /// A shapes graph with a random query.
    struct Case {
        shapes: String,
        query: String,
        kind: Kind,
        path: Option<Path>,
        parameter: Option<&'static str>,
    }

    fn case(seed: u64, terms: bool) -> Case {
        let mut q = Queries {
            rng: Rng::new(seed),
            names: 0,
            given: &[],
            path: false,
            terms,
        };
        // A pattern with a triple term is hard to match, so there are fewer of them at once.
        let depth = if terms { seed as usize % 3 } else { 2 };
        let form = q.rng.below(5);
        let kind = if form == 3 { Kind::Ask } else { Kind::Select };
        q.path = form == 1;
        q.given = match form {
            2 => &["$k"],
            3 => &["$k", "$value"],
            _ => &[],
        };
        let query = match kind {
            Kind::Select => q.select(depth, true),
            Kind::Ask => format!("ASK {}", q.group(depth)),
        };
        let parameter =
            (form == 2 || form == 3).then(|| q.pick(&[":n1", ":n2", ":absent", "1", "\"text\""]));
        let k = parameter.unwrap_or_default();
        let more = if terms {
            " ; sh:targetObjectsOf :says"
        } else {
            ""
        };
        let targets = format!("sh:targetSubjectsOf :p ; sh:targetNode :n0, :n9, :absent, 1{more}");
        let text = format!(
            "sh:prefixes :voc ; sh:{} \"\"\"{query}\"\"\"",
            match kind {
                Kind::Select => "select",
                Kind::Ask => "ask",
            }
        );
        let component = |validator: &str, class: &str| {
            format!(
                ":Of a sh:ConstraintComponent ; sh:parameter [ sh:path :k ] ;
                   sh:{validator} [ a sh:{class} ; {text} ] ."
            )
        };
        let mut path = None;
        let shapes = match form {
            0 => format!(":S a sh:NodeShape ; {targets} ; sh:sparql [ {text} ] ."),
            1 => {
                path = Some(Path::Alternative(vec![
                    Path::Predicate(format!("{EX}p").into()),
                    Path::Inverse(Box::new(Path::Predicate(format!("{EX}q").into()))),
                ]));
                format!(
                    ":S a sh:PropertyShape ; {targets} ; sh:sparql [ {text} ] ;
                       sh:path [ sh:alternativePath ( :p [ sh:inversePath :q ] ) ] ."
                )
            }
            2 => format!(
                ":S a sh:NodeShape ; {targets} ; :k {k} . {}",
                component("nodeValidator", "SPARQLSelectValidator")
            ),
            3 => format!(
                ":S a sh:PropertyShape ; {targets} ; sh:path :q ; :k {k} . {}",
                component("validator", "SPARQLAskValidator")
            ),
            _ => format!(
                ":S a sh:NodeShape ; {targets} ;
                   sh:property [ sh:path [ sh:zeroOrMorePath :r ] ; sh:node :T ] .
                 :T a sh:NodeShape ; sh:sparql [ {text} ] ."
            ),
        };
        Case {
            shapes: format!(
                "@prefix : <{EX}> . @prefix sh: <http://www.w3.org/ns/shacl#> .
                 @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
                 :voc sh:declare [ sh:prefix \"\" ; sh:namespace \"{EX}\"^^xsd:anyURI ] .
                 {shapes}"
            ),
            query,
            kind,
            path,
            parameter,
        }
    }

    /// With `ties`, the literals are two that are equal for `ORDER BY`.
    fn random_triple(rng: &mut Rng, terms: bool, ties: bool) -> String {
        let values = [
            "1",
            "2",
            "0.5",
            "1.0",
            "1e0",
            "0.1e0",
            "0.2e0",
            "0.7e0",
            "1e16",
            "\"text\"",
            "\"2026-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>",
            "\"2026-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTimeStamp>",
        ];
        let values = &values[if ties { 10 } else { 0 }..];
        let value = values[rng.below(values.len() as u64) as usize];
        // n8 and n9 are in the data only now and then, and no query names s.
        let s = rng.below(10).min(rng.below(10));
        if terms && rng.below(5) < 3 {
            let says = [":says", ":says", "rdf:reifies"][rng.below(3) as usize];
            let p = ["p", "p", "q"][rng.below(3) as usize];
            let (a, b, c) = (rng.below(4), rng.below(4), rng.below(4));
            let term = match rng.below(4) {
                0 => format!("<<( :n{a} :{p} {value} )>>"),
                1 => format!("<<( :n{a} :p <<( :n{b} :{p} :n{c} )>> )>>"),
                _ => format!("<<( :n{a} :{p} :n{b} )>>"),
            };
            return format!(":n{s} {says} {term} .");
        }
        let p = ["p", "p", "q", "q", "r", "s"][rng.below(6) as usize];
        if rng.below(4) == 0 || ties && rng.below(2) == 0 {
            return format!(":n{s} :{p} {value} .");
        }
        format!(":n{s} :{p} :n{} .", rng.below(10).min(rng.below(10)))
    }

    /// A subject, an object and a key.
    type Edge = [String; 3];

    /// A parallel edge that is no triple.
    fn random_other_edge(rng: &mut Rng) -> Edge {
        let node = |rng: &mut Rng| format!("{EX}n{}", rng.below(5));
        let p = [":p", ":q", ":r", ":says"][rng.below(4) as usize].replace(':', EX);
        match rng.below(3) {
            0 => [node(rng), "bad id".into(), p],
            1 => ["\"1\"".into(), node(rng), p],
            _ => [node(rng), node(rng), "knows".into()],
        }
    }

    /// A triple with a term at the limit of nesting or a little below.
    fn random_deep_triple(rng: &mut Rng) -> String {
        let levels = 60 + rng.below(5);
        let o = format!(":n{}", rng.below(4));
        let term = (0..levels).fold(o, |o, _| format!("<<( :n0 :p {o} )>>"));
        let p = [":p", ":q", ":says"][rng.below(3) as usize];
        format!(":n{} {p} {term} .", rng.below(5))
    }

    fn commit(g: &mut Graph, triples: &BTreeSet<String>) -> Snapshot {
        commit_with(g, triples, &BTreeSet::new())
    }

    fn commit_with(g: &mut Graph, triples: &BTreeSet<String>, others: &BTreeSet<Edge>) -> Snapshot {
        let text: String = triples.iter().map(String::as_str).collect();
        let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        let text = format!("@prefix : <{EX}> . @prefix rdf: <{rdf}> . {text}");
        rdf::load_into(g, &text, Format::Turtle, &ParseOptions::default()).unwrap();
        for [s, o, key] in others {
            for id in [s, o] {
                if !g.has_node(id) {
                    g.add_node(id).unwrap();
                }
            }
            let none = Vec::<(&str, crate::Value)>::new();
            g.add_parallel_edge(s, o, Some(key), 1, none).unwrap();
        }
        g.commit("")
    }

    /// Whether a query reads triples of every predicate.
    struct ReadsAll(bool);

    impl Reads for ReadsAll {
        fn follow(&mut self, _: u32, _: &Path, _: bool) -> u32 {
            0
        }

        fn merge(&mut self, _: &[u32]) -> u32 {
            0
        }

        fn around(&mut self, _: u32) {
            self.0 = true;
        }

        fn anywhere(&mut self, _: Option<&str>, p: Option<&str>, _: Option<&str>) {
            self.0 |= p.is_none();
        }
    }

    /// The same data and triples with a predicate that no query names. They change the numbers of
    /// neighbors, and so the order in which patterns are matched.
    fn with_noise(triples: &BTreeSet<String>, seed: u64) -> Snapshot {
        let mut rng = Rng::new(seed);
        let mut triples = triples.clone();
        for z in 0..24 {
            let n = rng.below(5);
            triples.insert(match rng.below(3) {
                0 => format!(":z{z} :noise :n{n} ."),
                _ => format!(":n{n} :noise :z{z} ."),
            });
        }
        commit(&mut Graph::new_multi(true), &triples)
    }

    #[test]
    fn one_plan_for_all_nodes_gives_what_values_insertion_gives() {
        for (terms, least) in [(false, [500, 40, 200]), (true, [400, 10, 200])] {
            let [solutions, inserted, noisy] = compare_with_values_insertion(terms);
            assert!(solutions > least[0], "{solutions} with solutions");
            assert!(inserted > least[1], "{inserted} with a path of length zero");
            assert!(noisy > least[2], "{noisy} that do not read every predicate");
        }
    }

    /// The numbers of nodes with solutions, of queries with a path that may have length zero, and of
    /// queries that are also evaluated beside triples that they do not read.
    fn compare_with_values_insertion(terms: bool) -> [usize; 3] {
        let (mut solutions, mut inserted, mut undisturbed) = (0, 0, 0);
        for seed in 0..400 {
            let (c, ties) = (case(seed, terms), seed % 3 == 0);
            let mut given: Vec<Var> = vec!["this".into()];
            if c.kind == Kind::Ask {
                given.push("value".into());
            }
            given.extend(c.parameter.map(|_| Var::from("k")));
            let path = c.path.as_ref();
            let q = Prebound::parse(&c.query, &prefixes(), c.kind, given.clone(), path);
            let q = q.unwrap_or_else(|e| panic!("{}: {e}", c.query));
            let mut rng = Rng::new(seed);
            let triples: BTreeSet<String> = (0..14)
                .map(|_| random_triple(&mut rng, terms, ties))
                .collect();
            let data = commit(&mut Graph::new_multi(true), &triples);
            let mut runner = Runner::new(&data, &Graphs::default());
            let mut all = ReadsAll(false);
            let origins = given.iter().map(|v| (v.clone(), Origin::State(0)));
            q.reads(origins.collect(), &mut all);
            let noise = (!all.0).then(|| with_noise(&triples, seed));
            let mut noise = noise.map(|s| Runner::new(&s, &Graphs::default()));
            undisturbed += usize::from(noise.is_some());
            for i in 0..if terms { 14 } else { 10 } {
                // The last ones are triple terms, most of them in the data.
                let node = |i: u64| -> Arc<str> {
                    match i.checked_sub(10) {
                        None => format!("{EX}n{i}").into(),
                        Some(i) => format!("<<( <{EX}n{i}> <{EX}p> <{EX}n{}> )>>", i / 2).into(),
                    }
                };
                let mut values = vec![(given[0].clone(), node(i))];
                if c.kind == Kind::Ask {
                    values.push((
                        given[1].clone(),
                        node(rng.below(if terms { 14 } else { 10 })),
                    ));
                }
                if let Some(k) = c.parameter {
                    let k = Term::from_node_id(&match k {
                        "1" => "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string(),
                        k => k.replace(':', EX),
                    });
                    values.push(("k".into(), k.unwrap().to_node_id().into()));
                }
                let sorted = |a: Answer| match a {
                    Answer::Solutions(vars, mut rows) => {
                        rows.sort();
                        Answer::Solutions(vars, rows)
                    }
                    other => other,
                };
                let ours = sorted(runner.run(&q, &values).unwrap());
                let letter = sorted(runner.run_inserted(&q, &values).unwrap());
                assert_eq!(ours, letter, "seed {seed}, {values:?}: {}", c.query);
                if let Some(runner) = &mut noise {
                    let beside = sorted(runner.run(&q, &values).unwrap());
                    assert_eq!(ours, beside, "seed {seed}, {values:?}: {}", c.query);
                }
                if let Answer::Solutions(_, rows) = &ours {
                    solutions += usize::from(!rows.is_empty());
                }
            }
            inserted += usize::from(!q.loose.is_empty());
        }
        [solutions, inserted, undisturbed]
    }

    /// `LIMIT`, `MIN` and `MAX` choose by the terms, in an order in which no two of them are equal, and
    /// not by the order in which the engine finds them. Half of the terms here are equal for `ORDER BY`,
    /// which leaves them as they are in a query without pre-bound variables.
    #[test]
    fn a_choice_among_solutions_follows_from_the_solutions() {
        let time = "\"2026-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>";
        let term = format!("<<( :n0 :p <<( :n0 :p {time} )>> )>>");
        // The kinds of terms in their order, and the terms as far as `ORDER BY` tells them apart.
        let kind = |t: &str| ["h", "\"", "<"].map(|c| t.starts_with(c)).map(|is| !is);
        let key = |t: &String| (kind(t), t.replace("Stamp", ""));
        let mut ties = 0;
        for seed in 0..400 {
            let mut rng = Rng::new(seed);
            let value = if rng.below(2) == 0 { time } else { &term };
            let triple = |_| {
                let o = match rng.below(4) {
                    0 | 1 => format!(":n{}", rng.below(4)),
                    2 => value.to_string(),
                    _ => value.replace("dateTime>", "dateTimeStamp>"),
                };
                let p = [":p", ":q"][rng.below(2) as usize];
                format!(":n{} {p} {o} .", rng.below(4))
            };
            let triples: BTreeSet<String> = (0..18).map(triple).collect();
            let mut pick = |of: &[&'static str]| of[rng.below(of.len() as u64) as usize];
            let patterns = [
                ["$this", pick(&[":p", ":q"]), pick(&["?x", "?y"]), ". "],
                [pick(&["?x", "?y"]), pick(&[":p", ":q"]), "?value", ". "],
                [
                    pick(&["?x", "?y", ":n1"]),
                    pick(&[":p", ":q"]),
                    pick(&["?y", "?value"]),
                    ". ",
                ],
            ];
            let patterns = patterns.map(|t| t.join(" ")).concat();
            let data = commit(&mut Graph::new_multi(true), &triples);
            for data in [data, with_noise(&triples, seed)] {
                for this in (0..4).map(|i| format!("{EX}n{i}")) {
                    let of_this = |query: String| -> Vec<String> {
                        let given = vec!["this".into()];
                        let q = Prebound::parse(&query, &prefixes(), Kind::Select, given, None);
                        let mut runner = Runner::new(&data, &Graphs::default());
                        let values = [("this".into(), this.as_str().into())];
                        let Answer::Solutions(_, rows) = runner.run(&q.unwrap(), &values).unwrap()
                        else {
                            unreachable!("it is a SELECT query");
                        };
                        rows.iter()
                            .flat_map(|r| r[1].as_deref().map(str::to_string))
                            .collect()
                    };
                    let mut all = of_this(format!("SELECT DISTINCT $this ?value {{ {patterns} }}"));
                    all.sort_by_key(|t| (kind(t), t.clone()));
                    ties += all.windows(2).filter(|w| key(&w[0]) == key(&w[1])).count();
                    for (function, chosen) in [("MIN", all.first()), ("MAX", all.last())] {
                        let found = of_this(format!(
                            "SELECT $this ({function}(?value) AS ?v) {{ {patterns} }} GROUP BY $this"
                        ));
                        assert_eq!(found.first(), chosen, "seed {seed}: {function} {patterns}");
                    }
                    for offset in 0..3 {
                        let found = of_this(format!(
                            "SELECT DISTINCT $this ?value {{ {patterns} }} LIMIT 1 OFFSET {offset}"
                        ));
                        assert_eq!(found.first(), all.get(offset), "seed {seed}: {patterns}");
                    }

                    let public = |order: &str| -> Vec<String> {
                        let query = format!(
                            "PREFIX : <{EX}> SELECT ?value {{ VALUES $this {{ <{this}> }} {patterns} }} {order}"
                        );
                        let found = sparql::query(&data, &query, &QueryOptions::default()).unwrap();
                        let rows = found.solutions().unwrap().rows();
                        rows.iter()
                            .flat_map(|r| r[0].as_ref().map(Term::to_node_id))
                            .collect()
                    };
                    let mut stable = public("");
                    stable.sort_by_key(key);
                    assert_eq!(public("ORDER BY ?value"), stable, "seed {seed}: {patterns}");
                }
            }
        }
        assert!(ties > 100, "{ties}");
    }

    /// A random path. Most of its steps may be empty.
    fn random_path(rng: &mut Rng, depth: u64) -> String {
        let choice = if depth == 0 { 0 } else { rng.below(12) };
        let mut part = || random_path(rng, depth.saturating_sub(1));
        match choice {
            0 | 1 => {
                let p = [":p", ":q", ":r", "^:p"][rng.below(4) as usize];
                let times = ["", "?", "?", "*"][rng.below(4) as usize];
                format!("{p}{times}")
            }
            2..=4 => format!("({}/{})", part(), part()),
            5 => format!("({}/{}/{})", part(), part(), part()),
            6 | 7 => format!("({}|{})", part(), part()),
            8 => format!("^({})", part()),
            9 => format!("({})?", part()),
            10 => format!("({})*", part()),
            _ => format!("({})+", part()),
        }
    }

    /// A query with such a path between two ends. Every group in it begins with `%`.
    fn along_a_path(rng: &mut Rng) -> String {
        let depth = 1 + rng.below(2);
        let path = random_path(rng, depth);
        let ends = ["$this", "$this", "$k", ":n1", ":n2", "?value"];
        let mut end = || ends[rng.below(6) as usize];
        let t = format!("{} {path} {} .", end(), end());
        let group = match rng.below(7) {
            0..=3 => t,
            4 => format!("$this :p ?x OPTIONAL {{ % {t} }}"),
            5 => format!("{t} ?value (:p|^:q)? ?x ."),
            _ => format!("FILTER EXISTS {{ % {t} }}"),
        };
        format!("SELECT $this ?value {{ % {group} }}")
    }

    #[test]
    fn paths_with_steps_that_may_be_empty_ask_whether_their_ends_are_in_the_graph() {
        let node = |i: u64| -> Arc<str> { format!("{EX}n{i}").into() };
        let prefix = format!("PREFIX : <{EX}> ");
        let (mut lonely, mut moved, mut validated, mut all) = (0, 0, 0, 0);
        for seed in 0..600 / ONE_IN as u64 {
            let mut rng = Rng::new(seed);
            let text = along_a_path(&mut rng);
            let given: Vec<Var> = vec!["this".into(), "k".into()];
            let plain = text.replace('%', "");
            let q = Prebound::parse(&plain, &prefixes(), Kind::Select, given.clone(), None);
            let q = q.unwrap_or_else(|e| panic!("{plain}: {e}"));
            let constant = rng.below(4);
            let shapes = format!(
                "@prefix : <{EX}> . @prefix sh: <http://www.w3.org/ns/shacl#> .
                 :S a sh:NodeShape ; sh:targetNode :n0, :n1, :n2, :n3 ; :k :n{constant} .
                 :Of a sh:ConstraintComponent ; sh:parameter [ sh:path :k ] ;
                   sh:nodeValidator [ a sh:SPARQLSelectValidator ; sh:select \"{prefix}{plain}\" ] ."
            );
            let shapes = Shapes::parse(&shapes, Format::Turtle, None).unwrap();
            // Nodes come with their first triple, and some of them stay when the last one goes.
            let mut edges: BTreeSet<[Arc<str>; 3]> = BTreeSet::new();
            let mut g = Graph::new_multi(true);
            let mut now = g.commit("");
            let build = |s: &Snapshot, policy| Validator::build_with(s, &shapes, policy, None);
            let mut ours = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative]
                .map(|policy| build(&now, policy).unwrap());
            for step in 0..8 {
                let mut runner = Runner::new(&now, &Graphs::default());
                for i in 0..16 {
                    let values = [node(i / 4), node(i % 4)];
                    let table =
                        format!("VALUES ($this $k) {{ (<{}> <{}>) }}", values[0], values[1]);
                    let letter = format!("{prefix}{}", text.replace('%', &table));
                    let letter = sparql::query(&now, &letter, &QueryOptions::default()).unwrap();
                    let row = |r: &Vec<Option<Term>>| -> Vec<Option<Arc<str>>> {
                        let id = |t: &Option<Term>| t.as_ref().map(|t| t.to_node_id().into());
                        r.iter().map(id).collect()
                    };
                    let mut letter: Vec<_> =
                        letter.solutions().unwrap().rows().iter().map(row).collect();
                    let values: Vec<_> = given.iter().cloned().zip(values).collect();
                    let Answer::Solutions(_, mut ours) = runner.run(&q, &values).unwrap() else {
                        unreachable!("it is a SELECT query");
                    };
                    letter.sort();
                    ours.sort();
                    assert_eq!(
                        ours, letter,
                        "seed {seed}, step {step}, {values:?}: {plain}"
                    );
                    let absent = |id: &Arc<str>| !edges.iter().any(|e| e[..2].contains(id));
                    let lone = |(v, id): &(Var, _)| q.loose.contains(v) && absent(id);
                    lonely += usize::from(values.iter().any(lone));
                }
                let key = [":p", ":q", ":r", ":other"][rng.below(4) as usize].replace(':', EX);
                let (s, o) = (node(rng.below(4)), node(rng.below(4)));
                let edge = [s.clone(), o.clone(), Arc::from(key.as_str())];
                if edges.remove(&edge) {
                    g.remove_parallel_edge(&s, &o, &key).unwrap();
                    if rng.below(2) == 0 && !edges.iter().any(|e| e[..2].contains(&s)) {
                        g.remove_node(&s).unwrap();
                    }
                } else {
                    edges.insert(edge);
                    for id in [&s, &o] {
                        if !g.has_node(id) {
                            g.add_node(id).unwrap();
                        }
                    }
                    let none = Vec::<(&str, crate::Value)>::new();
                    g.add_parallel_edge(&s, &o, Some(&key), 1, none).unwrap();
                }
                now = g.commit("");
                let fresh = build(&now, UpdatePolicy::Dynamic).unwrap();
                for v in &mut ours {
                    *v = v.at(&now).unwrap();
                    assert_eq!(
                        v.results(),
                        fresh.results(),
                        "seed {seed}, step {step}, {s} {key} {o}, {:?}: {plain}",
                        v.stats()
                    );
                    if v.mode() == UpdateMode::Incremental {
                        moved += 1;
                        validated += v.stats().validated_focus_nodes;
                        all += fresh.stats().validated_focus_nodes;
                    }
                }
            }
        }
        println!("{lonely} evaluations with a table, {moved} updates, {validated} of {all} nodes");
        assert!(
            lonely > 1000 / ONE_IN && moved > 5000 / ONE_IN,
            "{lonely}, {moved}"
        );
        assert!(validated * 2 < all, "{validated} of {all}");
    }

    /// Pre-bound values are joined to a pattern, so a triple term with one is still a variable, and a path
    /// of length zero leads to it only in the graph. An `EXISTS` puts them into its pattern.
    #[test]
    fn a_triple_term_with_a_pre_bound_variable_is_a_constant_in_exists_only() {
        let pattern = "<<( $this :p :n1 )>> :r? ?x";
        let queries = [
            format!("SELECT $this {{ {pattern} }}"),
            format!("SELECT $this {{ FILTER EXISTS {{ {pattern} }} }}"),
        ]
        .map(|q| Prebound::parse(&q, &prefixes(), Kind::Select, vec!["this".into()], None));
        let queries = queries.map(Result::unwrap);
        for (says, expected) in [("", [0, 1]), (":n2 :says <<( :n0 :p :n1 )>> .", [1, 1])] {
            let triples = [":n0 :p :n1 .", says].map(str::to_string);
            let data = commit(&mut Graph::new_multi(true), &triples.into());
            let mut runner = Runner::new(&data, &Graphs::default());
            let values = [("this".into(), format!("{EX}n0").into())];
            let count = |answer| match answer {
                Answer::Solutions(_, rows) => rows.len(),
                Answer::Boolean(_) => unreachable!("a SELECT"),
            };
            for (q, expected) in queries.iter().zip(expected) {
                let ours = count(runner.run(q, &values).unwrap());
                let letter = count(runner.run_inserted(q, &values).unwrap());
                assert_eq!([ours, letter], [expected; 2], "{says:?}: {:?}", q.source.0);
            }
        }
    }

    #[test]
    fn validation_follows_random_queries_through_versions() {
        let shapes = |terms: bool| move |seed: u64| case(seed, terms).shapes;
        let [moved, validated, all, violations, failed] =
            follow_through_versions(&shapes(false), false, false);
        let share = ONE_IN as u64;
        assert!(
            moved > 3000 / share && violations > 5000 / share,
            "{moved}, {violations}"
        );
        assert!(validated * 10 < all * 9, "{validated} of {all}");
        assert_eq!(failed, 0);
        // A triple term does not connect the variables in it, so more nodes are validated.
        let [moved, validated, all, violations, failed] =
            follow_through_versions(&shapes(true), true, false);
        // (Few of the queries have most of the results, and the first quarter has none of these.)
        let least = if share == 1 { 3000 } else { 200 };
        assert!(
            moved > 3000 / share && violations > least,
            "{moved}, {violations}"
        );
        assert!(validated < all, "{validated} of {all}");
        assert_eq!(failed, 0);
    }

    /// A shapes graph with a query whose groups are evaluated on their own, although a pattern beside them
    /// connects them to `$this`.
    fn groups_apart(seed: u64) -> String {
        let mut rng = Rng::new(seed);
        let mut pick = |of: &[&'static str]| of[rng.below(of.len() as u64) as usize];
        let predicates = [":p", ":q", ":r"];
        let mut parts = vec![format!("$this {} ?x . ", pick(&predicates))];
        for _ in 0..2 {
            let mut group = || {
                let (p, q) = (pick(&predicates), pick(&predicates));
                match pick(&["path", "path", "term", "terms", "two"]) {
                    "path" => format!("{{ ?x {p}{} ?o }} ", pick(&["", "", "?", "*"])),
                    "term" => format!("{{ ?x {p} ?o . BIND(TRIPLE(?x, :p, ?o) AS ?t) }} "),
                    "terms" => {
                        format!("{{ ?o {p} ?x . BIND(<<( :n0 :p <<( :n1 :p ?o )>> )>> AS ?t) }} ")
                    }
                    _ => format!("{{ ?x {p} ?y . ?y {q} ?o }} "),
                }
            };
            let (a, b) = (group(), group());
            let part = match pick(&["union", "union", "optional", "select", "exists"]) {
                "union" => format!("{a} UNION {b} "),
                "optional" => format!("OPTIONAL {a} "),
                "select" => format!("{{ SELECT $this ?x {a} }} "),
                _ => format!(
                    "FILTER NOT EXISTS {{ {a} UNION {b} $this {} ?o }} ",
                    pick(&predicates)
                ),
            };
            if pick(&["before", "after"]) == "before" {
                parts.insert(0, part);
            } else {
                parts.push(part);
            }
        }
        format!(
            "@prefix : <{EX}> . @prefix sh: <http://www.w3.org/ns/shacl#> .
             :S a sh:NodeShape ; sh:targetNode :n0, :n1, :n2, :n3 ; sh:sparql [ sh:select
               \"\"\"PREFIX : <{EX}> SELECT $this ?x {{ {} }}\"\"\" ] .",
            parts.concat()
        )
    }

    /// Updates fail on the versions on which new validations do, with the same error.
    #[test]
    fn validation_follows_random_queries_that_fail() {
        let shapes: [(&dyn Fn(u64) -> String, bool); 3] = [
            (&|seed| case(seed, false).shapes, false),
            (&|seed| case(seed, true).shapes, true),
            (&groups_apart, false),
        ];
        for (shapes, terms) in shapes {
            let [moved, _, _, violations, failed] = follow_through_versions(shapes, terms, true);
            let counts = [moved, violations, 5 * failed];
            assert!(
                counts.iter().all(|n| *n > 1000 / ONE_IN as u64),
                "{counts:?}"
            );
        }
    }

    /// The numbers of updates, of the focus nodes that they validated, of all focus nodes of their
    /// versions, of results and, if there are `hazards`, of versions on which queries fail.
    fn follow_through_versions(
        shapes: &dyn Fn(u64) -> String,
        terms: bool,
        hazards: bool,
    ) -> [u64; 5] {
        let (mut moved, mut validated, mut fresh_nodes, mut violations) = (0, 0, 0, 0);
        let mut failed = 0;
        for seed in 0..300 / ONE_IN as u64 {
            let (text, ties) = (shapes(seed), seed % 3 == 0);
            let shapes = Shapes::parse(&text, Format::Turtle, None)
                .unwrap_or_else(|e| panic!("{text}: {e}"));
            let mut rng = Rng::new(seed + 1000);
            let mut triples: BTreeSet<String> = (0..14)
                .map(|_| random_triple(&mut rng, terms, ties))
                .collect();
            let mut others: BTreeSet<Edge> = BTreeSet::new();
            let mut g = Graph::new_multi(true);
            let first = commit(&mut g, &triples);
            let build = |s: &Snapshot, policy| Validator::build_with(s, &shapes, policy, None);
            let mut ours = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative]
                .map(|policy| build(&first, policy).unwrap());
            for step in 0..8 {
                if hazards {
                    match rng.below(8) {
                        0 | 1 => {
                            others.insert(random_other_edge(&mut rng));
                        }
                        2 | 3 => {
                            triples.insert(random_deep_triple(&mut rng));
                        }
                        4 | 5 => {
                            others.clear();
                            triples.retain(|t| t.len() < 500);
                        }
                        _ => {}
                    }
                }
                for _ in 0..1 + rng.below(3) {
                    let t = random_triple(&mut rng, terms, ties);
                    if rng.below(2) == 0 {
                        triples.insert(t);
                    } else {
                        let nth = rng.below(triples.len().max(1) as u64) as usize;
                        if let Some(t) = triples.iter().nth(nth).cloned() {
                            triples.remove(&t);
                        }
                    }
                }
                let next = commit_with(&mut g, &triples, &others);
                let fresh = match build(&next, UpdatePolicy::Dynamic) {
                    Ok(fresh) => fresh,
                    Err(e) => {
                        for v in &ours {
                            let error = v.at(&next).expect_err(&text);
                            assert_eq!(error, e, "seed {seed}, step {step}: {text}");
                        }
                        failed += 1;
                        continue;
                    }
                };
                violations += fresh.result_count() as u64;
                for v in &mut ours {
                    *v = v.at(&next).unwrap();
                    assert_eq!(
                        v.results(),
                        fresh.results(),
                        "seed {seed}, step {step}, {:?}: {text}\n{triples:#?}",
                        v.stats()
                    );
                    if v.mode() == UpdateMode::Incremental {
                        moved += 1;
                        validated += v.stats().validated_focus_nodes;
                        fresh_nodes += fresh.stats().validated_focus_nodes;
                    }
                }
            }
        }
        println!(
            "{moved} updates, {validated} of {fresh_nodes} focus nodes, {violations} results, {failed} failures"
        );
        [moved, validated, fresh_nodes, violations, failed]
    }
}
