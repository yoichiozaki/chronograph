//! SPARQL 1.1 with the triple terms and annotations of SPARQL 1.2: queries over snapshots that
//! hold RDF, and updates of workspaces.
//!
//! Queries read the RDF mapping of [`crate::rdf`] directly: a triple pattern with a bound
//! subject reads that node's outgoing parallel edges, with a bound object its incoming ones,
//! and a pattern with only the predicate bound reads an index of edge keys built on first use
//! and kept with the snapshot. Named graphs are the graph part of edge keys, and the
//! annotations folded into edge attributes are queried as the reifier triples they stand for
//! (`?r rdf:reifies ?t ; :source ?x`, with `?t` the triple term), exactly as `rdf::serialize`
//! writes them.
//!
//! Supported: the prologue; `SELECT`, `ASK`, `CONSTRUCT` (with `CONSTRUCT WHERE`) and
//! `DESCRIBE` (concise bounded descriptions); `OPTIONAL`, `UNION`, `MINUS`, `FILTER`, `BIND`,
//! `VALUES`, subqueries, `EXISTS` / `NOT EXISTS`; property paths with every operator;
//! `GROUP BY`, `HAVING` and the aggregates `COUNT`, `SUM`, `MIN`, `MAX`, `AVG`, `SAMPLE` and
//! `GROUP_CONCAT`; `ORDER BY`, `DISTINCT`, `REDUCED`, `LIMIT` and `OFFSET`; `FROM`,
//! `FROM NAMED` and `GRAPH`; the built-in functions of section 17.4 (`REGEX` and `REPLACE` on
//! the XPath regular expressions of [`crate::regex`]) and the XSD casts. Not supported:
//! entailment regimes.
//!
//! This library opens no connection. `SERVICE` (federation) and `LOAD` are answered by functions of the
//! caller, [`Service`] and [`Loader`] in the options; without them they are errors. [`read_results`] reads
//! what an endpoint sends. Standing queries, [`query_history`] and SHACL have no `SERVICE`.
//!
//! From SPARQL 1.2 (the working draft of 22 December 2026) come triple terms `<<( s p o )>>`,
//! reified triples `<< s p o ~ r >>` and annotations `s p o {| p o |}` in patterns and templates,
//! the functions `TRIPLE`, `SUBJECT`, `PREDICATE`, `OBJECT`, `isTRIPLE`, `LANGDIR`, `STRLANGDIR`,
//! `hasLANG` and `hasLANGDIR`, and `VERSION`. Where the draft gives a query of SPARQL 1.1 another
//! answer than the Recommendation, the Recommendation decides.
//!
//! Without `ORDER BY` the order of solutions is still deterministic: it depends only on the
//! query, its options and the content of the snapshot.
//!
//! Queries and updates may come from anywhere: a text that nests more than 128 levels is a
//! syntax error, and what it repeats without nesting costs no stack, however long it is.
//!
//! ```
//! use chronograph_core::rdf::{self, Format, ParseOptions};
//! use chronograph_core::sparql::{self, QueryOptions};
//!
//! let s = rdf::parse(
//!     "PREFIX : <http://ex/> :a :knows :b . :b :knows :c . :c :name \"Cy\" .",
//!     Format::Turtle,
//!     &ParseOptions::default(),
//!     "v1",
//! )?;
//! let result = sparql::query(
//!     &s,
//!     "PREFIX : <http://ex/> SELECT ?who ?name { :a :knows+ ?who OPTIONAL { ?who :name ?name } }",
//!     &QueryOptions::default(),
//! )?;
//! let rows = result.solutions().unwrap();
//! assert_eq!(rows.len(), 2);
//! assert_eq!(rows.get(1, "name").unwrap().to_string(), "\"Cy\"");
//!
//! let mut g = s.branch();
//! let stats = sparql::update(
//!     &mut g,
//!     "PREFIX : <http://ex/> DELETE { ?x :knows ?y } INSERT { ?y :knownBy ?x } WHERE { ?x :knows ?y }",
//!     &Default::default(),
//! )?;
//! assert_eq!((stats.deleted, stats.inserted), (2, 2));
//!
//! // Statements about triples: the pattern reaches inside the annotation.
//! let claims = "PREFIX : <http://ex/> :flu :causedBy :virus {| :source :icd |} .";
//! let s = rdf::parse(claims, Format::Turtle, &ParseOptions::default(), "claims")?;
//! let who = "PREFIX : <http://ex/> SELECT ?cause { << :flu :causedBy ?cause >> :source :icd }";
//! let result = sparql::query(&s, who, &QueryOptions::default())?;
//! let cause = result.solutions().unwrap().get(0, "cause").unwrap();
//! assert_eq!(cause.to_string(), "<http://ex/virus>");
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod algebra;
mod ast;
mod change;
mod constants;
mod eval;
mod explain;
mod expr;
mod formats;
mod hash;
pub(crate) mod index;
mod numeric;
mod parser;
mod paths;
mod pipeline;
pub(crate) mod places;
pub(crate) mod prebound;
mod read;
mod regex;
mod results;
mod service;
mod standing;
pub(crate) mod store;
mod substitute;
mod update;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::cancel::Large;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::rdf::mapping::require_rdf_graph;
use crate::rdf::{Literal, Term, xsd};

use algebra::{Output, TPos};
use eval::{Dataset, Eval, Random, Row, Settings};
use store::{GraphSel, Store, Tid};

pub(crate) use change::append;
pub use explain::explain;
pub use read::{ResultsFormat, read_results};
pub use results::{Assertion, QueryResult, Solutions};
pub use service::{Document, Loader, Service};
pub use standing::{QueryChanges, StandingQuery, StandingStats, query_history, standing_query};
pub use update::UpdateStats;

/// The result of the functions that recurse along the nesting of a query: the error is behind a
/// pointer, which keeps their stack frames small.
type Boxed<T> = Result<T, Box<Error>>;

/// For `map_err` on a [`Boxed`] result.
#[allow(clippy::boxed_local)]
fn unbox(e: Box<Error>) -> Error {
    *e
}

/// Options of [`query`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryOptions {
    /// The base IRI of relative IRIs (before any `BASE` of the query) and of `IRI()`.
    pub base: Option<String>,
    /// Variables (with or without `?`) bound before evaluation: the initial solution of the outermost
    /// group pattern, as if it started with `VALUES`. `InvalidArgument` for a name that no query can
    /// write.
    pub bindings: Vec<(String, Term)>,
    /// The value of `NOW()`: the lexical form of an `xsd:dateTime`. Chronograph never reads a
    /// clock, so `NOW()` without it is an error.
    pub now: Option<String>,
    /// The seed of `RAND()`, `UUID()` and `STRUUID()` (deterministic sequences).
    pub seed: u64,
    /// The most solutions any step of the evaluation may produce (`None`: no limit);
    /// `LimitExceeded` beyond it. A step whose solutions are not all needed (because of `LIMIT`, `ASK`
    /// or `EXISTS`) stops before.
    pub max_solutions: Option<u64>,
    /// Who answers the `SERVICE` patterns, for example by a request over the network, which Chronograph does
    /// not make itself. Without it, `SERVICE` is an error, and one solution that binds nothing if it is
    /// `SILENT`. Standing queries and [`query_history`] do not use it.
    pub service: Option<Service>,
}

/// Options of [`update`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateOptions {
    /// The base IRI of relative IRIs and of `IRI()`, for the operations before the first `BASE`
    /// of the request (a `BASE` holds until the next one).
    pub base: Option<String>,
    /// Parameters shared by all operations (as in [`QueryOptions::bindings`]). Also allowed in
    /// `INSERT DATA`, `DELETE DATA` and as graph names (IRIs only).
    pub bindings: Vec<(String, Term)>,
    /// The value of `NOW()` (see [`QueryOptions::now`]).
    pub now: Option<String>,
    /// The seed of `RAND()`, `UUID()` and `STRUUID()`: one sequence for the whole request.
    pub seed: u64,
    /// The most solutions any step may produce (see [`QueryOptions::max_solutions`]).
    pub max_solutions: Option<u64>,
    /// Who fetches the documents of `LOAD`. Without it, `LOAD` is an error, and does nothing if it is
    /// `SILENT`.
    pub load: Option<Loader>,
    /// Who answers the `SERVICE` patterns of `WHERE` (see [`QueryOptions::service`]). An operation asks when its
    /// turn comes, with values of the workspace as the operations before it left it.
    pub service: Option<Service>,
}

fn settings(
    base: &Option<String>,
    now: &Option<String>,
    seed: u64,
    max: Option<u64>,
) -> Result<Settings> {
    let now = match now {
        Some(n) => {
            if !matches!(xsd::parse(n, xsd::DATE_TIME), Some(Ok(_))) {
                return Err(Error::InvalidArgument(format!(
                    "now must be an xsd:dateTime such as 2024-01-01T00:00:00Z, not {n:?}"
                )));
            }
            Some(Literal::typed(n, xsd::DATE_TIME)?)
        }
        None => None,
    };
    if let Some(b) = base {
        crate::rdf::iri::check_absolute(b)?;
    }
    Ok(Settings {
        now,
        seed,
        base: base.clone(),
        max_solutions: max,
        update: false,
        exact_order: false,
        service: None,
        load: None,
    })
}

/// Runs a SPARQL query on a snapshot that holds RDF (a directed multigraph, see
/// [`crate::rdf`]). Errors: `QuerySyntax` (with the byte offset) for malformed or invalid
/// queries, `RequiresDirected` / `RequiresMultigraph` for other snapshots, `InvalidArgument`
/// for unsupported features and where a pattern reads data that is not RDF (see [`crate::rdf`]),
/// `LimitExceeded` beyond [`QueryOptions::max_solutions`].
pub fn query(snapshot: &Snapshot, text: &str, options: &QueryOptions) -> Result<QueryResult> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    let q = parser::parse_query(text, options.base.as_deref())?;
    run_parsed(snapshot, &q, options)
}

fn run_parsed(snapshot: &Snapshot, q: &ast::Query, options: &QueryOptions) -> Result<QueryResult> {
    measured(snapshot, q, options).map(|(answer, _)| answer)
}

/// Work of the ordinary SPARQL cursor, for comparison with [`StandingStats`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryStats {
    /// Triples returned by scans, including those inside paths and EXISTS.
    pub scanned_triples: u64,
    /// Pairs of solutions compared at joins and MINUS.
    pub compared_rows: u64,
}

fn measured(
    snapshot: &Snapshot,
    q: &ast::Query,
    options: &QueryOptions,
) -> Result<(QueryResult, QueryStats)> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    let (bindings, settings) = inputs(q, options)?;
    let mut store = Store::of_snapshot(snapshot);
    let result = run_query(&mut store, q, &bindings, settings)?;
    Ok((
        result,
        QueryStats {
            scanned_triples: store.matched,
            compared_rows: store.compared,
        },
    ))
}

type Bindings = Vec<(ast::Var, Term)>;

fn inputs(q: &ast::Query, options: &QueryOptions) -> Result<(Bindings, Settings)> {
    let base = q.base.clone().or_else(|| options.base.clone());
    let settings = Settings {
        service: options.service.clone(),
        ..settings(&base, &options.now, options.seed, options.max_solutions)?
    };
    Ok((bindings(&options.bindings)?, settings))
}

fn bindings(values: &[(String, Term)]) -> Result<Bindings> {
    let mut bindings = Vec::with_capacity(values.len());
    let mut names = HashSet::with_capacity(values.len());
    for (name, term) in values {
        let name = name.strip_prefix(['?', '$']).unwrap_or(name);
        parser::check_variable_name(name)?;
        if !names.insert(name) {
            return Err(Error::InvalidArgument(format!("?{name} is bound twice")));
        }
        bindings.push((Arc::<str>::from(name), term.clone()));
    }
    Ok(bindings)
}

/// An empty RDF snapshot, to run the checks that need a compiled plan.
fn empty_snapshot() -> Snapshot {
    Graph::new_multi(true).commit("")
}

/// A parsed and checked query that can run on any number of snapshots.
#[derive(Clone, Debug)]
pub struct Query {
    ast: ast::Query,
}

impl Query {
    /// The query form: `SELECT`, `ASK`, `CONSTRUCT` or `DESCRIBE`.
    pub fn form(&self) -> &'static str {
        match self.ast.form {
            ast::Form::Select { .. } => "SELECT",
            ast::Form::Ask => "ASK",
            ast::Form::Construct(_) => "CONSTRUCT",
            ast::Form::Describe(_) => "DESCRIBE",
        }
    }

    /// Parses `text` and checks it (syntax, variable scopes, grouping): the errors of
    /// [`query`] that do not depend on data. `base` resolves relative IRIs.
    pub fn parse(text: &str, base: Option<&str>) -> Result<Query> {
        let ast = parser::parse_query(text, base)?;
        let mut store = Store::of_snapshot(&empty_snapshot());
        algebra::compile_with(&mut algebra::Translator::new(&mut store), &ast).map_err(unbox)?;
        Ok(Query { ast })
    }

    /// Runs the query on `snapshot` (as [`query`]; `options.base` is not used, the base was
    /// given to [`Query::parse`], except by `IRI()`).
    pub fn run(&self, snapshot: &Snapshot, options: &QueryOptions) -> Result<QueryResult> {
        run_parsed(snapshot, &self.ast, options)
    }

    /// Like [`Query::run`], returning the work of this evaluation alongside its answer.
    pub fn run_with_stats(
        &self,
        snapshot: &Snapshot,
        options: &QueryOptions,
    ) -> Result<(QueryResult, QueryStats)> {
        measured(snapshot, &self.ast, options)
    }
}

/// A parsed and checked update request.
#[derive(Clone, Debug)]
pub struct Update {
    ops: Vec<ast::Operation>,
    graph_vars: HashMap<ast::Var, usize>,
}

impl Update {
    /// Parses `text` and checks its graph patterns, like [`Query::parse`].
    pub fn parse(text: &str, base: Option<&str>) -> Result<Update> {
        Self::parse_with(text, base, &[])
    }

    fn parse_with(text: &str, base: Option<&str>, bindings: &[(ast::Var, Term)]) -> Result<Update> {
        let request = parser::parse_update_with(text, base, bindings)?;
        let mut store = Store::of_snapshot(&empty_snapshot());
        for operation in &request.ops {
            if let ast::UpdateOp::Modify { pattern, .. } = &operation.op {
                algebra::Translator::new(&mut store)
                    .group(pattern)
                    .map_err(unbox)?;
            }
        }
        Ok(request)
    }

    /// Runs the request on `graph` (as [`update`]).
    pub fn run(&self, graph: &mut Graph, options: &UpdateOptions) -> Result<UpdateStats> {
        self.run_with(graph, options, &bindings(&options.bindings)?)
    }

    fn run_with(
        &self,
        graph: &mut Graph,
        options: &UpdateOptions,
        bindings: &[(ast::Var, Term)],
    ) -> Result<UpdateStats> {
        require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
        for (name, value) in bindings {
            if !matches!(value, Term::Iri(_))
                && let Some(&position) = self.graph_vars.get(name)
            {
                return Err(Error::QuerySyntax {
                    position,
                    message: format!("graph name ?{name} must be an IRI"),
                });
            }
        }
        let settings = Settings {
            load: options.load.clone(),
            service: options.service.clone(),
            ..settings(
                &options.base,
                &options.now,
                options.seed,
                options.max_solutions,
            )?
        };
        update::run(graph, &self.ops, &settings, bindings)
    }
}

fn run_query(
    store: &mut Store,
    q: &ast::Query,
    bindings: &[(ast::Var, Term)],
    settings: Settings,
) -> Result<QueryResult> {
    let (plan, dataset) = translate(store, q, bindings, settings.service.is_some())?;
    evaluate(store, &plan, dataset, settings)
}

fn translate(
    store: &mut Store,
    q: &ast::Query,
    bindings: &[(ast::Var, Term)],
    services: bool,
) -> Result<(algebra::Plan, Dataset)> {
    let plan = {
        let mut t = algebra::Translator::new(store);
        t.services = services;
        t.set_initial(bindings);
        algebra::compile_with(&mut t, q).map_err(unbox)?
    };
    if let Some(reason) = plan.refused {
        return Err(Error::InvalidArgument(reason));
    }
    let dataset = match &q.dataset {
        Some(clause) => Dataset::of_clause(clause),
        None => Dataset {
            default: GraphSel::Default,
            named: None,
        },
    };
    Ok((plan, dataset))
}

fn evaluate(
    store: &mut Store,
    plan: &algebra::Plan,
    dataset: Dataset,
    settings: Settings,
) -> Result<QueryResult> {
    let mut random = Random::new(settings.seed);
    let mut ev = Eval::new(store, plan.slots, dataset, settings, &mut random);
    let mut solutions = ev.solutions(&plan.op);
    Ok(match &plan.output {
        Output::Select(columns) => {
            let mut solutions = Large::new(solutions.rest(&mut ev).map_err(unbox)?.into_iter());
            let mut rows = Large::new(Vec::with_capacity(solutions.len()));
            for row in solutions.by_ref() {
                ev.store.tick();
                let mut r = Vec::with_capacity(columns.len());
                for (_, s) in columns {
                    let t = row[*s];
                    r.push(if t.is_bound() {
                        Some(ev.store.term(t)?)
                    } else {
                        None
                    });
                }
                rows.push(r);
            }
            QueryResult::Solutions(Solutions {
                variables: columns.iter().map(|(n, _)| n.to_string()).collect(),
                rows: rows.into_inner(),
            })
        }
        Output::Ask => QueryResult::Boolean(solutions.any(&mut ev).map_err(unbox)?),
        Output::Construct(template) => {
            let rows = Large::new(solutions.rest(&mut ev).map_err(unbox)?);
            QueryResult::Graph(construct(&mut ev, &rows, template)?)
        }
        Output::Describe(targets) => {
            let rows = Large::new(solutions.rest(&mut ev).map_err(unbox)?);
            QueryResult::Graph(describe(&mut ev, &rows, targets)?)
        }
    })
}

/// A triple of a result graph, `None` if its subject is not an IRI or a blank node or its
/// predicate not an IRI. Any term can be its object: a triple is not a term, so it does not
/// count as a level of nesting.
fn asserted(s: Term, p: Term, o: Term) -> Option<Assertion> {
    match p {
        Term::Iri(p) if s.is_resource() => Some(Assertion(s, p, o)),
        _ => None,
    }
}

/// The triples of a template for every solution, without duplicates.
fn construct(
    ev: &mut Eval<'_>,
    rows: &[Row],
    template: &[algebra::TTriple],
) -> Result<Vec<Assertion>> {
    let mut out = Large::new(Vec::new());
    let mut seen: Large<HashSet<Assertion>> = Large::new(HashSet::new());
    for row in rows {
        ev.store.tick();
        let mut blanks: HashMap<Arc<str>, Term> = HashMap::new();
        let mut blank = |ev: &mut Eval<'_>, label: &Arc<str>| {
            let term = blanks.entry(label.clone());
            let term = term.or_insert_with(|| Term::blank_unchecked(ev.fresh_blank()));
            Some(term.clone())
        };
        for t in template {
            let (Some(s), Some(p), Some(o)) = (
                ev.instance(&t.s, row, &mut blank)?,
                ev.instance(&t.p, row, &mut blank)?,
                ev.instance(&t.o, row, &mut blank)?,
            ) else {
                continue;
            };
            if let Some(triple) = asserted(s, p, o)
                && seen.insert(triple.clone())
            {
                out.push(triple);
            }
        }
    }
    Ok(out.into_inner())
}

/// Concise bounded descriptions: the triples of each resource in the default graph, and those
/// of the blank nodes they lead to.
fn describe(ev: &mut Eval<'_>, rows: &[Row], targets: &[TPos]) -> Result<Vec<Assertion>> {
    let mut resources: Vec<Tid> = Vec::new();
    let mut listed: HashSet<Tid> = HashSet::new();
    for t in targets {
        match t {
            TPos::Const(c) => {
                let id = ev.store.intern(c);
                if listed.insert(id) {
                    resources.push(id);
                }
            }
            TPos::Var(s) => {
                for row in rows {
                    ev.store.tick();
                    let v = row[*s];
                    if v.is_bound() && listed.insert(v) {
                        resources.push(v);
                    }
                }
            }
            TPos::Blank(_) | TPos::Triple(_) => {}
        }
    }
    let graph = ev.dataset.default.clone();
    let mut out = Vec::new();
    let mut seen: HashSet<Assertion> = HashSet::new();
    let mut visited: HashSet<Tid> = HashSet::new();
    let mut queue: Vec<Tid> = resources;
    while let Some(r) = queue.pop() {
        if !visited.insert(r) {
            continue;
        }
        let mut scan = ev.store.scan([Some(r), None, None], &graph);
        while let Some([s, p, o]) = scan.next(ev.store)? {
            let (s, p, o) = (ev.store.term(s)?, ev.store.term(p)?, ev.store.term(o)?);
            if let Term::BlankNode(_) = &o {
                let id = ev.store.intern(&o);
                queue.push(id);
            }
            if let Some(triple) = asserted(s, p, o)
                && seen.insert(triple.clone())
            {
                out.push(triple);
            }
        }
    }
    Ok(out)
}

/// Runs a SPARQL Update request on a workspace that holds RDF (a directed multigraph),
/// all or nothing: on error the workspace and its pending changes are unchanged. Supported:
/// `INSERT DATA`, `DELETE DATA`, `DELETE WHERE`, `DELETE` / `INSERT ... WHERE` (with `WITH`
/// and `USING`), `CLEAR`, `DROP`, `CREATE`, `ADD`, `MOVE` and `COPY`, and `LOAD` with a
/// [`Loader`] in the options (without one it is an error, or does nothing if it is `SILENT`). Empty graphs are not represented, so
/// `CREATE` changes nothing and `CLEAR` / `DROP` of a graph without triples is an error
/// unless `SILENT`. Errors as for [`query`].
///
/// The triples of the workspace stay under the mapping of [`crate::rdf`]: blank nodes have the
/// labels that loading the resulting dataset would give, and reifiers fold into annotations.
/// Everything that RDF does not see stays as it is: weights, attributes of nodes, nodes without
/// triples and edges that are no triples. A blank node with such data, or connected to one that has
/// some, keeps its label.
pub fn update(graph: &mut Graph, text: &str, options: &UpdateOptions) -> Result<UpdateStats> {
    require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    let bindings = bindings(&options.bindings)?;
    Update::parse_with(text, options.base.as_deref(), &bindings)?
        .run_with(graph, options, &bindings)
}
