//! Standing queries: a query registered once and moved across versions like an index.
//!
//! [`StandingQuery::build`] evaluates a query (the language of [`super::query`]) on a
//! snapshot, and [`StandingQuery::at`] moves it to a descendant version by evaluating only the
//! matches that involve changed elements, with delta queries in the style of Delta Generic
//! Join (Kankanamge, Sahu, Mhedhbi, Chen and Salihoglu, *Graphflow: An active graph database*,
//! SIGMOD 2017). The result always equals a fresh [`super::query`] on the version, row for
//! row and in the same order. [`StandingQuery::changes`] lists the rows that appeared and
//! disappeared between two versions (a multiset difference), and
//! [`StandingQuery::timeline`] the changes along a sequence of versions.
//!
//! * **Maintained**: every clause that reads. `MATCH` and `OPTIONAL MATCH` with patterns of fixed
//!   and variable length (relationship isomorphism included), named or not, `WHERE`, `UNWIND`, `WITH` and
//!   `RETURN` with `DISTINCT`, aggregates, `ORDER BY`, `SKIP` and `LIMIT`, `UNION` and `UNION ALL`.
//!   Pattern predicates, pattern comprehensions, `EXISTS` and `COUNT` with `MATCH`, `WHERE` and any `RETURN`
//!   inside, and with such subqueries in them (`subqueries`).
//!   Node, edge, weight, attribute and label changes are followed; `degree` and its variants
//!   make a node's edges part of what a match reads. `count` and integer `sum` are maintained
//!   through counts; `min`, `max`, `avg`, `collect`, `stDev` and `stDevP`, the percentiles,
//!   `DISTINCT` aggregates and `sum` of floats are recomputed for the groups whose matches
//!   changed. `SKIP` and `LIMIT` are applied when the rows are read.
//! * **Recomputed**: queries with `shortestPath` or `allShortestPaths`, those with an `OPTIONAL MATCH`, a
//!   `WITH` or an `UNWIND` in a subquery, and those of which a part, or a part of a subquery, has more than 128 steps
//!   in its patterns: the start
//!   of a pattern and each hop (a relationship with the node after it) count one, and so does an
//!   `UNWIND` or a `WITH`.
//!   Such a query is evaluated from scratch on every version that has changed in something that it reads:
//!   [`StandingQuery::at`] reports [`UpdateMode::Rebuild`] with the construct as the reason, and
//!   [`StandingQuery::is_maintained`] is `false`.
//!
//! A standing query goes through every match, also where a query stops at its `LIMIT`. A full evaluation
//! that takes more than `max(1,000,000, 64 × edges)` units of work is given up: the version is evaluated as
//! a fresh query, with that reason, and the next one tries again. (What subqueries examine counts for that only if the
//! query has a `LIMIT`: without one, a fresh query examines the same.)
//!
//! With a [`StandingOptions::max_rows`] limit, the state also has the number of complete rows of
//! every step. A fresh query gives at most as many, so while none is above the limit it cannot
//! fail and the result is maintained. Otherwise the version is evaluated as a fresh query, with
//! that reason, and the next one tries again.
//!
//! The rows of a query are kept wherever a projection needs all of them (`ORDER BY`, `DISTINCT`,
//! aggregates, a page), and an update goes from one such *stage* to the next: each takes the
//! changed elements and the rows that the one before lost and gained (`shape` for the stages,
//! `search` for their matches, `state` for their rows, `keys` for the order).
//!
//! A standing query evaluates every match of its query: an error that a query avoids by
//! stopping after its `SKIP` and `LIMIT` page (see [`super::query`]) is raised by a maintained
//! evaluation, and the standing query then falls back to evaluating every version from scratch
//! (with that reason) for as long as the error persists.
//!
//! ```
//! use std::collections::BTreeMap;
//! use chronograph_core::{Graph, UpdateMode, UpdatePolicy, Value};
//! use chronograph_core::query::{StandingOptions, StandingQuery};
//!
//! let mut g = Graph::directed();
//! g.add_nodes(["a", "b", "c"])?;
//! g.add_edges([("a", "b", 1), ("b", "c", 1)])?;
//! let v1 = g.commit("v1");
//! let options = StandingOptions::new().with_policy(UpdatePolicy::Dynamic);
//! let text = "MATCH (x)-->(y)-->(z) RETURN x, z";
//! let paths = StandingQuery::build_with(&v1, text, &BTreeMap::new(), options)?;
//! assert_eq!(paths.result().rows, [vec![Value::from("a"), Value::from("c")]]);
//!
//! g.add_edge("c", "a", 1)?;
//! g.remove_edge("a", "b")?;
//! let v2 = paths.at(&g.commit("v2"))?;
//! assert_eq!(v2.mode(), UpdateMode::Incremental);
//! assert_eq!(v2.result().rows, [vec![Value::from("b"), Value::from("a")]]);
//! let changes = paths.changes(&v2)?;
//! assert_eq!(changes.added, [vec![Value::from("b"), Value::from("a")]]);
//! assert_eq!(changes.removed, [vec![Value::from("a"), Value::from("c")]]);
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod history;
mod keys;
mod search;
mod shape;
mod state;
mod subqueries;
mod view;

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::spans::{HistoryStats, QueryHistory, RowSpan};
pub use history::{query_history, query_history_with};

use super::analysis::has_aggregate;
use super::eval::Cx;
use super::exec::{self, Answer, Kept, Layout, Program, ProjectOp, Row};
use super::links::Links;
use super::lists::Lists;
use super::syntax::{self, Statement};
use super::value::V;
use super::{QueryOptions, QueryResult};
use crate::attrs::{Attrs, Value};
use crate::cancel::{Large, Ticker};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::order::end_ids;
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::symbols::NamesView;
use crate::version::{VersionId, VersionMeta};

use keys::{MatchKey, Order, Part, Values};
use search::{Changed, Rows, Search, Side, Stop, Work};
use shape::{Keys, Reads, Stage};
use state::{Anchors, Body, Ctx, Delta, Page, Untouched};
use view::HandleView;

pub(super) use subqueries::steps_that_rebuild;

/// Options of a [`StandingQuery`], inherited by every version derived with
/// [`StandingQuery::at`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct StandingOptions {
    /// Which changes `at` maintains incrementally (see [`StandingQuery::at`]).
    pub policy: UpdatePolicy,
    /// The limit per step of a fresh query on each version (see [`QueryOptions::max_rows`]).
    pub max_rows: Option<u64>,
    /// See [`StandingOptions::with_budgets`].
    budgets: Option<[u64; 2]>,
}

impl StandingOptions {
    /// The defaults: the conservative policy and no row limit.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the update policy.
    pub fn with_policy(mut self, policy: UpdatePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Sets the row limit. The result is maintained while no step has more complete rows; the
    /// other versions are evaluated as fresh queries, which a `LIMIT` can stop early enough.
    pub fn with_max_rows(mut self, max_rows: Option<u64>) -> Self {
        self.max_rows = max_rows;
        self
    }

    /// Sets how much work an update and a full evaluation may do, instead of what the last full evaluation and
    /// the graph allow. For tests, which reach every place where the work can run out only with little.
    #[doc(hidden)]
    pub fn with_budgets(mut self, update: u64, full: u64) -> Self {
        self.budgets = Some([update, full]);
        self
    }
}

/// Counters describing how one [`StandingQuery`] version was produced. For a rebuild after an
/// abandoned update they add up both.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StandingStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous version and this one (0 for a build).
    pub version_steps: u64,
    /// Nodes whose existence, or attributes or degree as far as the query reads them, differ
    /// between the two versions.
    pub changed_nodes: u64,
    /// Edges whose existence, or weight or attributes as far as the query reads them, differ.
    pub changed_edges: u64,
    /// Seeds the delta queries started from: a changed element at a step of a pattern that can
    /// bind it, in both versions.
    pub seeds: u64,
    /// Matches that the stages of the query lost in the previous version plus those that they
    /// gained in the target.
    pub delta_rows: u64,
    /// Rows of the result added and removed (the change feed from the previous version); a
    /// build counts every row as added.
    pub added_rows: u64,
    /// See `added_rows`.
    pub removed_rows: u64,
    /// Groups (aggregation or `DISTINCT`) whose row was evaluated again.
    pub affected_groups: u64,
    /// Work units: candidate nodes and edges the matcher examined (and seeds), in the update
    /// and in the evaluation of a build or rebuild.
    pub work: u64,
    /// Nodes of the persistent result (rows, groups and members of every stage) an update copied
    /// from the previous version or allocated; every other node is shared with it. 0 for builds
    /// and rebuilds.
    pub copied_blocks: u64,
}

impl StandingStats {
    fn new(mode: UpdateMode) -> Self {
        StandingStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_nodes: 0,
            changed_edges: 0,
            seeds: 0,
            delta_rows: 0,
            added_rows: 0,
            removed_rows: 0,
            affected_groups: 0,
            work: 0,
            copied_blocks: 0,
        }
    }
}

/// The rows that appeared and disappeared between two versions of a standing query, as a
/// multiset difference of their results (see [`StandingQuery::changes`]). Each list is in a
/// fixed order of rows: column by column, values of different types in the order null,
/// booleans, integers, floats, strings, lists, maps, and values of one type by value (strings
/// and map keys in UTF-8 byte order, floats in IEEE 754 total order).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryChanges {
    /// The version the changes lead to.
    pub version_id: VersionId,
    /// Column names.
    pub columns: Vec<String>,
    /// Rows of the newer result that the older one lacks.
    pub added: Vec<Vec<Value>>,
    /// Rows of the older result that the newer one lacks.
    pub removed: Vec<Vec<Value>>,
}

/// A query and what the maintenance knows about it, shared by every version.
struct Compiled {
    text: String,
    params: BTreeMap<String, Value>,
    options: QueryOptions,
    /// See [`StandingOptions::with_budgets`].
    budgets: Option<[u64; 2]>,
    stmt: Statement,
    /// The right sides of the `IN`s of `stmt` with `params`, for every version.
    lists: Arc<Lists>,
    columns: Vec<String>,
    /// The construct that makes the query recomputed, if any.
    unsupported: Option<&'static str>,
    reads: Reads,
    /// See [`shape::late_trails`].
    late_trails: Vec<u64>,
}

impl Compiled {
    /// The planned query for one version. It keeps the answers of the subqueries that take nothing from
    /// outside, of which the version has these `answers` already.
    fn plan(&self, answers: &[Option<Answer>]) -> Result<Program<'_>> {
        let mut program = exec::plan(&self.stmt, &self.params, self.options)?;
        program.lists = self.lists.clone();
        program.kept = Some(Kept::new(program.subs.len(), answers));
        Ok(program)
    }
}

/// What is maintained of one version of a stage.
#[derive(Clone)]
struct StageState {
    /// The rows of the stage before that patterns of this one start or end at.
    anchors: Anchors,
    body: Body,
    /// With a row limit: the rows of every step (see [`Rows`]).
    counts: Vec<u64>,
}

impl StageState {
    /// The state of a stage, unless one of its steps gives more rows than `limit`: those counted, or
    /// its projection (which gives a row without any match if it aggregates everything).
    fn within(
        limit: Option<u64>,
        anchors: Anchors,
        body: Body,
        counts: Vec<u64>,
    ) -> std::result::Result<Self, Stop> {
        let mut rows = counts.iter().copied().chain([body.out.len() as u64]);
        if limit.is_some_and(|limit| rows.any(|n| n > limit)) {
            return Err(Stop::Rows);
        }
        Ok(StageState {
            anchors,
            body,
            counts,
        })
    }
}

/// The maintained result of one version: that of every stage of every part, and the rows of a
/// `UNION` without duplicates. Cloning takes time for every stage, not for its rows.
#[derive(Clone)]
struct State {
    parts: Vec<Vec<StageState>>,
    union: Option<Body>,
    /// `SKIP` and `LIMIT` of the `RETURN` of every part.
    pages: Vec<(usize, Option<usize>)>,
    /// What the subqueries that take nothing from outside answer, as far as a row has asked them.
    answers: Vec<Option<Answer>>,
}

impl State {
    /// The rows of the result: one page after the other.
    fn pages(&self) -> impl Iterator<Item = Page<'_>> {
        let page = |body, (skip, limit)| Page {
            body,
            skip,
            limit,
            filtered: false,
        };
        let parts = self.parts.iter().filter(|_| self.union.is_none());
        let last = parts.zip(&self.pages).map(move |(stages, &at)| {
            let last = stages.last().expect("a part ends with a stage");
            page(&last.body, at)
        });
        let union = self.union.iter().map(move |body| page(body, (0, None)));
        last.chain(union)
    }

    /// Stops if the parts of the query together give more rows than `limit`: a query counts them
    /// before a `UNION` removes the duplicates.
    fn check_results(
        &self,
        planned: &Planned<'_, '_>,
        limit: Option<u64>,
    ) -> std::result::Result<(), Stop> {
        let Some(limit) = limit else {
            return Ok(());
        };
        let parts = self.parts.iter().zip(&planned.parts);
        let rows = parts.map(|(states, stages)| {
            let last = states.last().zip(stages.last());
            last.map_or(0, |(state, (_, ctx))| {
                Page::new(&state.body, ctx.ret).len() as u64
            })
        });
        if rows.sum::<u64>() > limit {
            return Err(Stop::Rows);
        }
        Ok(())
    }

    /// Every body.
    fn bodies(&self) -> impl Iterator<Item = &Body> {
        let stages = self.parts.iter().flatten().map(|s| &s.body);
        stages.chain(&self.union)
    }
}

/// The result of one version.
#[derive(Clone)]
enum Data {
    Maintained(State),
    /// Evaluated from scratch, with the reason (rows as values, in the query's order).
    Recomputed {
        rows: Arc<[Values]>,
        reason: String,
    },
}

struct Inner {
    /// Identifies this version of the standing query (for change feeds).
    id: u64,
    /// The version `at` derived this one from.
    parent: Option<u64>,
    query: Arc<Compiled>,
    snapshot: Snapshot,
    data: Data,
    /// Rows added and removed since `parent`, in output form.
    delta: Option<(Vec<Values>, Vec<Values>)>,
    stats: StandingStats,
    /// Work of the last full evaluation in this version's history (the update budget).
    fresh_work: u64,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Updates rebuild once their work exceeds the work of the last full evaluation, or this much.
const MIN_BUDGET: u64 = 4096;

/// Full evaluations are given up beyond 64 units of work for each edge, or this much.
const MIN_BOUND: u64 = 1_000_000;

/// A query maintained across versions (see the [module documentation](self)). Immutable;
/// cloning is `O(1)`.
#[derive(Clone)]
pub struct StandingQuery {
    inner: Arc<Inner>,
    policy: UpdatePolicy,
}

impl fmt::Debug for StandingQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandingQuery")
            .field("version_id", &self.version_id())
            .field("rows", &self.row_count())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.policy)
            .finish()
    }
}

/// The stages of a planned query with the projections at their ends, as a build or an update uses
/// them.
struct Planned<'p, 'q> {
    parts: Vec<Vec<(Stage<'p, 'q>, Ctx<'p>)>>,
    /// The projection that removes the duplicates of a `UNION`.
    union: Option<Ctx<'p>>,
}

impl<'p, 'q> Planned<'p, 'q> {
    /// `union` is what [`shape::union`] gives for the program.
    fn new(
        program: &'p Program<'q>,
        union: Option<&'p (ProjectOp, Layout)>,
        names: &NamesView,
        directed: bool,
    ) -> Self {
        let mut parts: Vec<Vec<(Stage, Ctx)>> = Vec::new();
        for plan in &program.parts {
            let mut stages: Vec<(Stage, Ctx)> = Vec::new();
            for stage in shape::stages(plan, directed) {
                let before = stages.last().map(|(_, ctx)| ctx.order.clone());
                let inputs = before.into_iter().collect();
                let ctx = context(stage.end, stage.layout, stage.parts(), inputs, names);
                stages.push((stage, ctx));
            }
            parts.push(stages);
        }
        let last = parts.iter().filter_map(|stages| stages.last());
        let inputs = last.map(|(_, ctx)| ctx.order.clone()).collect();
        let union = union.map(|(op, layout)| {
            // Its matches choose a part and a row of it.
            context(op, layout, vec![Part::Number], inputs, names)
        });
        Planned { parts, union }
    }
}

/// What a build or an update needs to know of the projection `ret`, which reads rows of `layout`,
/// whose keys have the given parts, and which go on from the rows in the orders `inputs`.
fn context<'p>(
    ret: &'p ProjectOp,
    layout: &'p Layout,
    parts: Vec<Part>,
    inputs: Vec<Arc<Order>>,
    names: &NamesView,
) -> Ctx<'p> {
    let aggs = if ret.aggregating {
        let calls = shape::aggregate_calls(ret).into_iter();
        calls.map(|e| (e, shape::classify(e))).collect()
    } else {
        Vec::new()
    };
    let descending = ret
        .order
        .iter()
        .map(|(_, descending)| *descending)
        .collect();
    Ctx {
        ret,
        slots: &layout.slots,
        width: layout.width(),
        aggs,
        grouped: ret.aggregating || ret.distinct,
        global: ret.aggregating && ret.items.iter().all(|(e, _)| has_aggregate(e)),
        order: Arc::new(Order::new(names.clone(), parts, descending, inputs)),
    }
}

/// The match with which the row `at` of part `part` of a `UNION` joins the others.
fn joined(part: usize, (at, values): &state::Entry) -> (MatchKey, Row) {
    let key = MatchKey {
        input: Some(at.clone()),
        choices: vec![part as u32].into(),
        trails: Links::default(),
    };
    (key, values.iter().cloned().map(Some).collect())
}

/// Evaluates a maintained query on `snapshot` with the standing matcher.
fn maintained(
    query: &Compiled,
    program: &Program<'_>,
    snapshot: &Snapshot,
    work: &mut Work,
) -> std::result::Result<State, Stop> {
    let limit = query.options.max_rows;
    let names = snapshot.names();
    let kinds = program.kinds_for_all(snapshot);
    let content = snapshot.with_lookups(&kinds);
    let view = HandleView::new(snapshot, &content, &names);
    let cx = Cx {
        view: &view,
        params: &query.params,
        program: Some(program),
    };
    let union = shape::union(program);
    let planned = Planned::new(program, union.as_ref(), &names, view.directed);
    let (changed, touched) = (Changed::default(), HashSet::new());
    let mut parts = Vec::with_capacity(planned.parts.len());
    let mut pages = Vec::with_capacity(planned.parts.len());
    let mut rows = Vec::new();
    for (part, stages) in planned.parts.iter().enumerate() {
        let mut states: Vec<StageState> = Vec::with_capacity(stages.len());
        let mut before: Option<&Ctx> = None;
        for (stage, ctx) in stages {
            let mut found = Large::new(Vec::new());
            let mut emit = |key: MatchKey, row: &Row| {
                found.push((key, row.clone()));
                Ok(())
            };
            let mut counted = limit.map(|limit| Rows::new(stage, limit));
            let rows = counted.as_mut();
            let mut search = Search::new(&cx, stage, &changed, &touched, work, rows);
            let mut anchors = Anchors::new();
            match (states.last(), before) {
                (Some(last), Some(before)) => {
                    let inputs = Page::new(&last.body, before.ret).entries()?;
                    for input in &inputs {
                        search.all(Some(input.clone()), &mut emit)?;
                    }
                    anchors = state::anchors(&stage.anchors, &inputs, &before.order);
                }
                _ => search.all(None, &mut emit)?,
            }
            let body = Body::build(ctx, &cx, found.into_inner())?;
            work.subqueries(&cx)?;
            let counts = counted.map_or_else(Vec::new, |rows| rows.counts);
            states.push(StageState::within(limit, anchors, body, counts)?);
            before = Some(ctx);
        }
        let (last, ret) = (
            states.last().expect("a part ends with a stage"),
            before.expect("a part ends with a stage").ret,
        );
        if planned.union.is_some() {
            let entries = Page::new(&last.body, ret).entries()?;
            rows.extend(entries.iter().map(|e| joined(part, e)));
        }
        pages.push(ret.page);
        parts.push(states);
    }
    let union = match &planned.union {
        Some(ctx) => Some(Body::build(ctx, &cx, rows)?),
        None => None,
    };
    let state = State {
        parts,
        union,
        pages,
        answers: program.answers(),
    };
    state.check_results(&planned, limit)?;
    Ok(state)
}

/// What `stop` means if one of `programs` has done all the work that it may: its subqueries end with an error then. Counts
/// what they have done since `work` was told.
fn out_of_work(stop: Stop, programs: &[&Program<'_>], work: &mut Work) -> Stop {
    let is_spent = programs.iter().any(|program| program.is_spent());
    work.done += programs.iter().map(|p| p.work.take()).sum::<u64>();
    match stop {
        Stop::Fail(_) if is_spent => Stop::Budget,
        stop => stop,
    }
}

/// The rows of a fresh query on `snapshot`, as values, and its matching work.
fn fresh(query: &Compiled, snapshot: &Snapshot) -> Result<(Arc<[Values]>, u64)> {
    let ticker = Ticker::new();
    let (result, work) =
        exec::run_counted_with(snapshot, &query.stmt, &query.params, &query.options)?;
    let rows = result.rows.iter().map(|row| {
        ticker.tick();
        row.iter().map(V::from_value).collect()
    });
    Ok((rows.collect::<Vec<_>>().into(), work))
}

/// Why a query with the construct `what` is not maintained.
fn recomputed(what: &str) -> String {
    format!("the query uses {what}, which standing queries evaluate from scratch")
}

/// The reason why a standing query for `stmt` is not maintained, if it is not.
pub(super) fn why_recomputed(stmt: &Statement) -> Option<String> {
    shape::unsupported(stmt).map(recomputed)
}

/// The evaluation of a version on which a step of the query gives more rows than the limit. A fresh
/// query can have a result all the same, as it stops at a `LIMIT`.
fn over_the_limit(query: &Compiled, snapshot: &Snapshot) -> Result<(Data, u64)> {
    let limit = query.options.max_rows.expect("a query with a row limit");
    let (rows, work) = fresh(query, snapshot)?;
    let reason = format!(
        "a step of the query gives more than {limit} rows (max_rows), so the standing query \
         evaluates every version from scratch while one does"
    );
    Ok((Data::Recomputed { rows, reason }, work))
}

/// The most work of a full evaluation of `program` on `snapshot`, and the most of its subqueries: without a
/// `LIMIT` a query runs all of them as well, and what they match is not kept.
fn bound(query: &Compiled, program: &Program<'_>, snapshot: &Snapshot) -> (u64, u64) {
    let edges = snapshot.edge_count() as u64;
    let bound = query.budgets.map_or_else(
        || edges.saturating_mul(64).max(MIN_BOUND),
        |[_, full]| full,
    );
    let subqueries = if program.has_limit() { bound } else { u64::MAX };
    (bound, subqueries)
}

/// A full evaluation of `query` on `snapshot`: maintained if possible, otherwise from scratch
/// with the reason. Returns the data and the matching work, and how much of that an update has done already that
/// has planned `begun` for this version.
fn evaluate(
    query: &Compiled,
    snapshot: &Snapshot,
    begun: Option<&Program<'_>>,
) -> Result<(Data, u64, u64)> {
    if let Some(what) = query.unsupported {
        let reason = recomputed(what);
        let (rows, work) = fresh(query, snapshot)?;
        return Ok((Data::Recomputed { rows, reason }, work, 0));
    }
    let program = query.plan(&[])?;
    let kept = program.kept.as_ref().expect("a plan that keeps answers");
    if let Some(begun) = begun.and_then(|program| program.kept.as_ref()) {
        kept.take_found(begun);
    }
    let (data, work) = evaluate_with(query, &program, snapshot)?;
    Ok((data, work, kept.spared.get()))
}

/// [`evaluate`] with the `program` for the version.
fn evaluate_with(
    query: &Compiled,
    program: &Program<'_>,
    snapshot: &Snapshot,
) -> Result<(Data, u64)> {
    let (bound, subqueries) = bound(query, program, snapshot);
    program.allowed.set(subqueries);
    let mut work = Work {
        done: 0,
        budget: bound,
        seeds: 0,
        whole: program.has_limit(),
    };
    let state = maintained(query, program, snapshot, &mut work);
    match state.map_err(|stop| out_of_work(stop, &[program], &mut work)) {
        Ok(state) => Ok((Data::Maintained(state), work.done)),
        Err(Stop::Rows) => {
            let (data, more) = over_the_limit(query, snapshot)?;
            Ok((data, work.done + more))
        }
        Err(Stop::Budget) => {
            // A query can stop at its `LIMIT` long before it has seen every match.
            let (rows, more) = fresh(query, snapshot)?;
            let reason = format!(
                "going through every match takes more than {bound} units of work, so the standing \
                 query evaluates every version from scratch while it does"
            );
            Ok((Data::Recomputed { rows, reason }, work.done + more))
        }
        Err(_) => {
            // The query's own evaluation reports the error it meets first; if it meets none
            // (the error is in a row after its SKIP and LIMIT page), every version is
            // evaluated from scratch until a full evaluation succeeds again.
            let (rows, more) = fresh(query, snapshot)?;
            let reason = "a row that the query skips (after its SKIP and LIMIT page) raises an \
                          error, so the standing query evaluates every version from scratch"
                .to_string();
            Ok((Data::Recomputed { rows, reason }, work.done + more))
        }
    }
}

/// The first change on `path` that the conservative policy does not maintain: a removed node
/// or edge, or a changed weight or attribute that the query reads; of several of a kind in one
/// commit the one with the smallest IDs (see [`crate::order`]).
fn first_removal(path: &[&VersionMeta], target: &Snapshot, reads: &Reads) -> Option<String> {
    let names = target.names();
    let ends = |u, v| end_ids(&names, target.is_directed(), (u, v));
    path.iter().find_map(|meta| {
        let version = meta.id();
        let delta = &meta.delta;
        let removed = delta.nodes.iter().filter(|c| c.before && !c.after);
        if let Some(node) = removed.map(|c| names.get(c.node)).min() {
            return Some(format!("node {node:?} removed in version {version}"));
        }
        let edges = delta.edges.iter().filter_map(|c| {
            let what = match (c.before, c.after) {
                (Some(_), None) => "removed",
                (Some(b), Some(a)) if a != b && reads.weights => "reweighted",
                _ => return None,
            };
            Some((ends(c.u, c.v), what))
        });
        if let Some(((u, v), what)) = edges.min() {
            return Some(format!("edge ({u:?}, {v:?}) {what} in version {version}"));
        }
        // Whatever is left in these lists was added.
        let nodes: HashSet<_> = delta.nodes.iter().map(|c| c.node).collect();
        let attrs = delta.node_attrs().iter();
        let attrs = attrs.filter(|c| reads.node_keys.reads(&c.key) && !nodes.contains(&c.node));
        if let Some((node, key)) = attrs.map(|c| (names.get(c.node), &*c.key)).min() {
            return Some(format!(
                "attribute {key:?} of node {node:?} changed in version {version}"
            ));
        }
        let added = delta.edges.iter().filter(|c| c.before.is_none());
        let edges: HashSet<_> = added.map(|c| (c.u, c.v)).collect();
        let attrs = delta.edge_attrs().iter();
        let attrs = attrs.filter(|c| reads.edge_keys.reads(&c.key) && !edges.contains(&(c.u, c.v)));
        let ((u, v), key) = attrs.map(|c| (ends(c.u, c.v), &*c.key)).min()?;
        Some(format!(
            "attribute {key:?} of edge ({u:?}, {v:?}) changed in version {version}"
        ))
    })
}

/// Whether the attributes a query reads (`keys`) differ.
fn attrs_differ(a: Option<&Arc<Attrs>>, b: Option<&Arc<Attrs>>, keys: &Keys) -> bool {
    match keys {
        Keys::All => match (a, b) {
            (Some(x), Some(y)) => !Arc::ptr_eq(x, y) && x != y,
            (None, None) => false,
            _ => true,
        },
        Keys::Some(set) => set
            .iter()
            .any(|k| a.and_then(|m| m.get(k)) != b.and_then(|m| m.get(k))),
    }
}

fn degrees(s: &GraphState, h: u32) -> (usize, usize) {
    (s.out(h).len(), s.inc(h).len())
}

/// The elements that the commits on `path` touched and whose state, as far as the query reads
/// it, differs between `old` and `new`.
fn changed(old: &Snapshot, new: &Snapshot, path: &[&VersionMeta], reads: &Reads) -> Changed {
    let mut nodes = HashSet::new();
    let mut edges = HashSet::new();
    for meta in path {
        let delta = &meta.delta;
        nodes.extend(delta.nodes.iter().map(|c| c.node));
        for c in delta.edges.iter() {
            edges.insert((c.u, c.v));
            if reads.degrees && c.before.is_some() != c.after.is_some() {
                nodes.insert(c.u);
                nodes.insert(c.v);
            }
        }
        for c in delta.node_attrs().iter() {
            if reads.node_keys.reads(&c.key) {
                nodes.insert(c.node);
            }
        }
        for c in delta.edge_attrs().iter() {
            if reads.edge_keys.reads(&c.key) {
                edges.insert((c.u, c.v));
            }
        }
    }
    still_changed((nodes, edges), [old, new], reads)
}

/// Those of the `nodes` and `edges` (by their storage keys) whose state, as far as `reads` says, differs
/// between the two versions.
fn still_changed(
    (nodes, edges): (HashSet<u32>, HashSet<(u32, u32)>),
    [old, new]: [&Snapshot; 2],
    reads: &Reads,
) -> Changed {
    let ticker = Ticker::new();
    let (a, b) = (old.state(), new.state());
    let names = new.names();
    let nodes = nodes.into_iter().filter(|&h| {
        ticker.tick();
        match (a.contains(h), b.contains(h)) {
            (true, true) => {
                attrs_differ(a.node_attr_map(h), b.node_attr_map(h), &reads.node_keys)
                    || (reads.degrees && degrees(a, h) != degrees(b, h))
            }
            (x, y) => x != y,
        }
    });
    let edges = edges.into_iter().filter(|&(u, v)| {
        ticker.tick();
        match (a.edge_weight(u, v, &names), b.edge_weight(u, v, &names)) {
            (Some(x), Some(y)) => {
                (reads.weights && x != y)
                    || attrs_differ(
                        a.edge_attr_map((u, v)),
                        b.edge_attr_map((u, v)),
                        &reads.edge_keys,
                    )
            }
            (x, y) => x.is_some() != y.is_some(),
        }
    });
    Changed::new(nodes.collect(), edges.collect(), new)
}

impl StandingQuery {
    /// Evaluates `text` (a read-only query, see [`super::query`]) with `params` on `snapshot`
    /// (mode `Build`) with the default options. Errors like [`super::query`]: `QuerySyntax` for
    /// malformed text, `InvalidArgument` for errors while running.
    pub fn build(
        snapshot: &Snapshot,
        text: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<Self> {
        Self::build_with(snapshot, text, params, StandingOptions::default())
    }

    /// [`StandingQuery::build`] with explicit options.
    pub fn build_with(
        snapshot: &Snapshot,
        text: &str,
        params: &BTreeMap<String, Value>,
        options: StandingOptions,
    ) -> Result<Self> {
        let params = super::named_params(params)?.into_owned();
        let stmt = syntax::parse(text, true)?;
        let limits = QueryOptions {
            max_rows: options.max_rows,
        };
        let program = exec::plan(&stmt, &params, limits)?;
        let late_trails = shape::late_trails(&program);
        let Program { columns, lists, .. } = program;
        let query = Arc::new(Compiled {
            lists,
            text: text.to_owned(),
            params,
            options: limits,
            budgets: options.budgets,
            columns,
            unsupported: shape::unsupported(&stmt),
            reads: Reads::of(&stmt),
            late_trails,
            stmt,
        });
        let (data, work, _) = evaluate(&query, snapshot, None)?;
        let mut stats = StandingStats::new(UpdateMode::Build);
        stats.work = work;
        let me = Inner {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            parent: None,
            query,
            snapshot: snapshot.clone(),
            data,
            delta: None,
            stats,
            fresh_work: work,
        };
        let mut out = StandingQuery {
            inner: Arc::new(me),
            policy: options.policy,
        };
        let rows = out.row_count() as u64;
        Arc::get_mut(&mut out.inner)
            .expect("a new standing query is not shared")
            .stats
            .added_rows = rows;
        Ok(out)
    }

    /// The standing query for `target`: the same version (a clone) or a strict descendant in
    /// the same lineage (`UnrelatedLineage` / `NotDescendant` otherwise; nothing changes).
    ///
    /// * `Conservative` (default): incremental when no commit on the way removes a node or an
    ///   edge or changes a weight or an attribute that the query reads (insertions only);
    ///   otherwise a rebuild with the first such change as the reason.
    /// * `Dynamic`: every change is incremental.
    ///
    /// Under both policies there is a rebuild when the graph gets as many edges as a trail like
    /// `-[*3 {x: 1 / a.y}]->` needs: only from then on a query checks such properties, which can
    /// raise an error, and it checks them on the edges from before as well.
    ///
    /// An update finds the matches lost on the previous version and gained on the target with
    /// delta queries seeded at the changed elements. One whose work exceeds the work of the
    /// last full evaluation in this query's history (at least 4096 units) stops and rebuilds
    /// with the reason; a query that standing queries do not maintain is evaluated from
    /// scratch (mode `Rebuild`, the construct as the reason), and so is a version on which a step
    /// has more complete rows than [`StandingOptions::max_rows`], or on which going through every match
    /// takes too long. If nothing has changed that such a query reads, it keeps its result (mode
    /// `Incremental`, no work). Errors like [`super::query`] on
    /// the target, and the standing query is unchanged.
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let inner = &self.inner;
        let me = &inner.snapshot;
        let Some(path) = me.path_to(target)? else {
            return Ok(self.clone());
        };
        let query = &inner.query;
        let changed = changed(me, target, &path, &query.reads);
        let mut stats = StandingStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        stats.changed_nodes = changed.nodes.len() as u64;
        stats.changed_edges = changed.edges.len() as u64;
        let state = match &inner.data {
            // The rows depend on nothing else than what the query reads.
            Data::Recomputed { .. } if changed.is_empty() => {
                return Ok(self.derived(
                    target,
                    inner.data.clone(),
                    (Vec::new(), Vec::new()),
                    stats,
                    inner.fresh_work,
                ));
            }
            Data::Recomputed { reason, .. } => {
                let reason = format!("the previous version was evaluated from scratch: {reason}");
                return self.rebuild(target, stats, reason, None);
            }
            Data::Maintained(state) => state,
        };
        if self.policy == UpdatePolicy::Conservative
            && let Some(reason) = first_removal(&path, target, &query.reads)
        {
            return self.rebuild(target, stats, reason, None);
        }
        // Only from this version on, a query checks edges from before.
        let edges = [me, target].map(|s| s.edge_count() as u64);
        let mut late = query.late_trails.iter();
        if let Some(min) = late.find(|min| edges[0] < **min && **min <= edges[1]) {
            let reason = format!(
                "the graph now has the {min} edges that a trail of the query needs, so that the \
                 query checks properties of its relationships that can raise an error"
            );
            return self.rebuild(target, stats, reason, None);
        }
        let budget = query
            .budgets
            .map_or_else(|| inner.fresh_work.max(MIN_BUDGET), |[update, _]| update);
        // An evaluation from scratch can go on with the answers that the update has found.
        let program = query.plan(&[])?;
        program.kept.iter().for_each(Kept::note);
        match self.update(state, &program, target, &changed, budget, &mut stats) {
            Ok(next) => Ok(next),
            Err(Stop::Matched) => unreachable!("only a probe stops at a match"),
            Err(Stop::Rows) => {
                let (data, work) = over_the_limit(query, target)?;
                Ok(self.replaced(target, stats, String::new(), data, work))
            }
            Err(Stop::Budget) => {
                let reason = format!(
                    "the update's work exceeded its budget of {budget} units (the work of the \
                     last full evaluation, at least {MIN_BUDGET})"
                );
                self.rebuild(target, stats, reason, Some(&program))
            }
            Err(Stop::Everywhere(reason)) => {
                self.rebuild(target, stats, reason.to_string(), Some(&program))
            }
            Err(Stop::Fail(e)) => {
                // A fresh evaluation raises the error itself (the update evaluates what a fresh
                // evaluation would); if it does not, its result is used.
                let reason =
                    format!("the update met an error that a full evaluation does not: {e}");
                self.rebuild(target, stats, reason, Some(&program))
            }
        }
    }

    /// The version `target`, for which `program` is planned.
    fn update(
        &self,
        old: &State,
        program: &Program<'_>,
        target: &Snapshot,
        changed: &Changed,
        budget: u64,
        stats: &mut StandingStats,
    ) -> std::result::Result<Self, Stop> {
        let inner = &self.inner;
        let mut work = Work {
            done: 0,
            budget,
            seeds: 0,
            whole: true,
        };
        // (Each version has its own answers of the subqueries that are the same for all rows.)
        let asks = program.subs.iter().any(Option::is_some);
        let earlier = asks.then(|| inner.query.plan(&old.answers)).transpose()?;
        let programs = [earlier.as_ref().unwrap_or(program), program];
        programs.iter().for_each(|p| p.allowed.set(budget));
        let moved = self.moved(old, programs, target, changed, &mut work, stats);
        let moved = moved.map_err(|stop| out_of_work(stop, &programs, &mut work));
        stats.work += work.done;
        stats.seeds += work.seeds;
        let (state, delta) = moved?;
        let names = target.names();
        let normal = |rows: &[state::Entry]| -> Vec<Values> {
            rows.iter().map(|(_, r)| state::normal(r, &names)).collect()
        };
        let (added, removed) = state::difference(normal(&delta.lost), normal(&delta.gained));
        stats.added_rows = added.len() as u64;
        stats.removed_rows = removed.len() as u64;
        let data = Data::Maintained(state);
        Ok(self.derived(
            target,
            data,
            (added, removed),
            stats.clone(),
            inner.fresh_work,
        ))
    }

    /// The version `target` with `data`, which this one became, and the rows added and removed.
    fn derived(
        &self,
        target: &Snapshot,
        data: Data,
        delta: (Vec<Values>, Vec<Values>),
        stats: StandingStats,
        fresh_work: u64,
    ) -> Self {
        let inner = &self.inner;
        StandingQuery {
            inner: Arc::new(Inner {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                parent: Some(inner.id),
                query: inner.query.clone(),
                snapshot: target.clone(),
                data,
                delta: Some(delta),
                stats,
                fresh_work,
            }),
            policy: self.policy,
        }
    }

    /// The state `old` moved to `target`, and the rows of the result that it lost and gained:
    /// stage by stage, each with the rows that the one before lost and gained and with the
    /// changed elements. `programs` are the query planned for the two versions.
    fn moved(
        &self,
        old: &State,
        programs: [&Program<'_>; 2],
        target: &Snapshot,
        changed: &Changed,
        work: &mut Work,
        stats: &mut StandingStats,
    ) -> std::result::Result<(State, Delta), Stop> {
        let (source, query) = (&self.inner.snapshot, &self.inner.query);
        let program = programs[1];
        let kinds = program.kinds_for_all(target);
        let names = target.names();
        let (before, after) = (source.with_lookups(&kinds), target.with_lookups(&kinds));
        let views = [
            HandleView::new(source, &before, &names),
            HandleView::new(target, &after, &names),
        ];
        let [old_cx, new_cx] = [0, 1].map(|i| Cx {
            view: &views[i],
            params: &query.params,
            program: Some(programs[i]),
        });
        let versions = [source, target];
        let marked = subqueries::mark([&old_cx, &new_cx], query, changed, versions, work)?;
        let changed = marked.as_ref().unwrap_or(changed);
        // What the rows have of the answers that are the same for all of them is from before: it would have
        // stopped otherwise. (One within another may have changed all the same.)
        let asked = program.answers();
        program.keep(&old.answers);
        let union = shape::union(program);
        let planned = Planned::new(program, union.as_ref(), &names, target.is_directed());
        let limit = query.options.max_rows;
        let clean = |v: &V| !touches(v, changed, &views[1]);
        let touched = HashSet::new();
        let mut state = State {
            parts: Vec::with_capacity(old.parts.len()),
            union: None,
            pages: old.pages.clone(),
            answers: Vec::new(),
        };
        let mut result = Delta::default();
        let mut rows = [Vec::new(), Vec::new()];
        for (part, (stages, was)) in planned.parts.iter().zip(&old.parts).enumerate() {
            let mut now: Vec<StageState> = Vec::with_capacity(stages.len());
            // What the stage before lost and gained.
            let mut delta = Delta::default();
            for (k, ((stage, ctx), was)) in stages.iter().zip(was).enumerate() {
                // (What the target gains can be too much alone. What is lost was within the limit.)
                let most = [None, limit].map(|limit| limit.unwrap_or(u64::MAX));
                let [lost_rows, gained_rows] =
                    most.map(|most| limit.map(|_| Rows::new(stage, most)));
                let side = |cx, rows| Side {
                    cx,
                    found: Vec::new(),
                    rows,
                };
                let mut sides = [side(&old_cx, lost_rows), side(&new_cx, gained_rows)];
                let mut anchors = was.anchors.clone();
                if let Some((_, before)) = k.checked_sub(1).map(|k| &stages[k]) {
                    for (side, inputs) in sides.iter_mut().zip([&delta.lost, &delta.gained]) {
                        let mut search = Search::new(
                            side.cx,
                            stage,
                            changed,
                            &touched,
                            work,
                            side.rows.as_mut(),
                        );
                        for input in inputs {
                            search.all(Some(input.clone()), &mut |key, row| {
                                side.found.push((key, row.clone()));
                                Ok(())
                            })?;
                        }
                    }
                    let copies = &mut stats.copied_blocks;
                    let columns = &stage.anchors;
                    state::move_anchors(&mut anchors, columns, &delta, &before.order, copies)?;
                    let page = Page::new(&now[k - 1].body, before.ret);
                    let untouched = Untouched::new(page, &delta.gained, &anchors);
                    search::delta(&mut sides, stage, changed, Some(&untouched), work)?;
                } else {
                    search::delta(&mut sides, stage, changed, None, work)?;
                }
                let [(lost, fewer), (gained, more)] = sides.map(|side| (side.found, side.rows));
                let counts = match (fewer, more) {
                    (Some(fewer), Some(more)) => {
                        let changes = more.counts.iter().zip(&fewer.counts);
                        let counts = was.counts.iter().zip(changes);
                        counts.map(|(n, (more, fewer))| n + more - fewer).collect()
                    }
                    _ => Vec::new(),
                };
                stats.delta_rows += (lost.len() + gained.len()) as u64;
                let (body, moves) = was.body.update(ctx, &old_cx, &new_cx, lost, gained)?;
                work.subqueries(&old_cx)?;
                work.subqueries(&new_cx)?;
                stats.copied_blocks += moves.copies;
                stats.affected_groups += moves.groups;
                let pages = [&was.body, &body].map(|body| Page::new(body, ctx.ret));
                delta = Delta::of(pages[0], pages[1], moves, &ctx.order, &clean)?;
                now.push(StageState::within(limit, anchors, body, counts)?);
            }
            state.parts.push(now);
            if planned.union.is_some() {
                for (rows, entries) in rows.iter_mut().zip([&delta.lost, &delta.gained]) {
                    rows.extend(entries.iter().map(|e| joined(part, e)));
                }
            } else {
                result.lost.append(&mut delta.lost);
                result.gained.append(&mut delta.gained);
            }
        }
        if let (Some(ctx), Some(was)) = (&planned.union, &old.union) {
            let [lost, gained] = rows;
            let (body, moves) = was.update(ctx, &old_cx, &new_cx, lost, gained)?;
            stats.copied_blocks += moves.copies;
            stats.affected_groups += moves.groups;
            let pages = [was, &body].map(|body| Page::new(body, ctx.ret));
            result = Delta::of(pages[0], pages[1], moves, &ctx.order, &clean)?;
            state.union = Some(body);
        }
        state.check_results(&planned, limit)?;
        let now = old.answers.iter().zip(asked).zip(program.answers());
        let now = now.map(|((old, asked), now)| match (old, asked) {
            // (Those from before are lists that rows hold already.)
            (Some(Some(was)), Some(Some(is)))
                if state::rows(slice::from_ref(was), slice::from_ref(&is)).is_eq() =>
            {
                old.clone()
            }
            _ => now,
        });
        state.answers = now.collect();
        Ok((state, result))
    }

    fn rebuild(
        &self,
        target: &Snapshot,
        mut stats: StandingStats,
        reason: String,
        program: Option<&Program<'_>>,
    ) -> Result<Self> {
        let (data, work, spared) = evaluate(&self.inner.query, target, program)?;
        stats.work -= spared;
        Ok(self.replaced(target, stats, reason, data, work))
    }

    /// The version `target` with `data`, the outcome of a full evaluation that took `work`.
    fn replaced(
        &self,
        target: &Snapshot,
        mut stats: StandingStats,
        reason: String,
        data: Data,
        work: u64,
    ) -> Self {
        let inner = &self.inner;
        stats.mode = UpdateMode::Rebuild;
        // A version evaluated from scratch reports why; a maintained one what triggered it.
        stats.reason = Some(match &data {
            Data::Recomputed { reason: why, .. } => why.clone(),
            Data::Maintained(_) => reason,
        });
        stats.work += work;
        stats.copied_blocks = 0;
        stats.affected_groups = 0;
        let names = target.names();
        let old = normal_rows(&inner.data, &names);
        let new = normal_rows(&data, &names);
        let (added, removed) = state::difference(old, new);
        stats.added_rows = added.len() as u64;
        stats.removed_rows = removed.len() as u64;
        let fresh_work = if matches!(data, Data::Maintained(_)) {
            work
        } else {
            inner.fresh_work
        };
        self.derived(target, data, (added, removed), stats, fresh_work)
    }

    /// The rows that appeared (`added`) and disappeared (`removed`) from this version's result
    /// to `other`'s, as a multiset difference: a row that occurs twice in one result and once
    /// in the other counts once. Rows compare by exact value (integers and floats differ,
    /// floats by their bits) and are listed in the fixed order of [`QueryChanges`], so a row
    /// that only moves within an ordered result is not a change; for a query with `SKIP` or
    /// `LIMIT` the results are its pages. `other` must be a version of the same query (text
    /// and parameters, not necessarily the same row limit or policy; `IndexMismatch` otherwise)
    /// in the same lineage (`UnrelatedLineage`):
    /// any version, sibling or ancestor. `O(c log c)` for `c` changed rows from a version to
    /// one that [`StandingQuery::at`] derived from it or back, `O(r log r)` for `r` rows
    /// otherwise.
    pub fn changes(&self, other: &StandingQuery) -> Result<QueryChanges> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if a.query.text != b.query.text || a.query.params != b.query.params {
            return Err(Error::IndexMismatch(
                "the texts or the parameters of the queries differ".into(),
            ));
        }
        let names = b.snapshot.names();
        let (added, removed) = if Arc::ptr_eq(a, b) {
            (Vec::new(), Vec::new())
        } else if let (Some(p), Some((added, removed))) = (b.parent, &b.delta)
            && p == a.id
        {
            (added.clone(), removed.clone())
        } else if let (Some(p), Some((added, removed))) = (a.parent, &a.delta)
            && p == b.id
        {
            (removed.clone(), added.clone())
        } else {
            let old = normal_rows(&a.data, &names);
            let new = normal_rows(&b.data, &names);
            state::difference(old, new)
        };
        let values = |rows: Vec<Values>| -> Vec<Vec<Value>> {
            rows.iter()
                .map(|r| r.iter().map(|v| state::output(v, &names)).collect())
                .collect()
        };
        Ok(QueryChanges {
            version_id: b.snapshot.version_id(),
            columns: b.query.columns.clone(),
            added: values(added),
            removed: values(removed),
        })
    }

    /// The changes along `versions`, each a descendant of (or the same as) the one before, the
    /// first of this version: for each, [`StandingQuery::changes`] from the version before
    /// (this one for the first) to [`StandingQuery::at`] that version. Errors like `at`, and names the
    /// version at which it failed ([`Error::AtVersion`]).
    pub fn timeline(&self, versions: &[Snapshot]) -> Result<Vec<QueryChanges>> {
        crate::spans::timeline(self, versions, Self::at, Self::changes)
    }

    /// The result: equal to [`super::query`] of the text on this version. `O(rows)` (plus
    /// `O(log n)` to reach a `SKIP`).
    pub fn result(&self) -> QueryResult {
        let names = self.inner.snapshot.names();
        let rows = page_rows(&self.inner.data)
            .iter()
            .map(|r| r.iter().map(|v| state::output(v, &names)).collect())
            .collect();
        QueryResult {
            columns: self.inner.query.columns.clone(),
            rows,
        }
    }

    /// Number of rows of the result. `O(1)` (for each part of a `UNION ALL`).
    pub fn row_count(&self) -> usize {
        match &self.inner.data {
            Data::Maintained(state) => state.pages().map(|page| page.len()).sum(),
            Data::Recomputed { rows, .. } => rows.len(),
        }
    }

    /// Column names.
    pub fn columns(&self) -> &[String] {
        &self.inner.query.columns
    }

    /// The query's text.
    pub fn text(&self) -> &str {
        &self.inner.query.text
    }

    /// The query's parameters, by their names without `$`.
    pub fn params(&self) -> &BTreeMap<String, Value> {
        &self.inner.query.params
    }

    /// Whether [`StandingQuery::at`] maintains this result incrementally (`false` for a query
    /// with constructs evaluated from scratch, while a step has more rows than the row limit, while
    /// going through every match takes too long, and while a maintained evaluation raises an error that the query skips).
    pub fn is_maintained(&self) -> bool {
        matches!(self.inner.data, Data::Maintained(_))
    }

    /// The same standing query with another update policy for future [`StandingQuery::at`]
    /// calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        StandingQuery {
            inner: self.inner.clone(),
            policy,
        }
    }

    /// Update policy.
    pub fn policy(&self) -> UpdatePolicy {
        self.policy
    }

    /// Version this standing query describes.
    pub fn version_id(&self) -> VersionId {
        self.inner.snapshot.version_id()
    }

    /// Snapshot this standing query describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.inner.snapshot
    }

    /// How this version was produced.
    pub fn mode(&self) -> UpdateMode {
        self.inner.stats.mode
    }

    /// Work counters of the operation that produced this version.
    pub fn stats(&self) -> &StandingStats {
        &self.inner.stats
    }

    /// Whether the rows of both versions are the same objects in memory, node by node of their
    /// persistent result (`(shared, total)` over this version's nodes): versions share every
    /// node an update left untouched.
    #[doc(hidden)]
    pub fn shared_rows(&self, other: &StandingQuery) -> (usize, usize) {
        match (&self.inner.data, &other.inner.data) {
            (Data::Maintained(a), Data::Maintained(b)) => {
                let nodes = a.bodies().zip(b.bodies());
                let nodes = nodes.map(|(a, b)| a.out.shared_nodes(&b.out));
                nodes.fold((0, 0), |(shared, total), (t, s)| (shared + s, total + t))
            }
            _ => (0, 0),
        }
    }
}

/// Whether the query may read something of an element in `v` that changed: a relationship leads
/// to its two nodes.
fn touches(v: &V, changed: &Changed, view: &HandleView<'_>) -> bool {
    match v {
        V::Node(n) => changed.node(*n),
        V::Edge(a, b) => changed.node(*a) || changed.node(*b) || changed.edge(view.key(*a, *b)),
        V::Path(path) => {
            changed.node(path.start)
                || path.links.back().any(|link| {
                    changed.node(link.node) || changed.edge(view.key(link.edge.0, link.edge.1))
                })
        }
        V::List(items) => items.items().iter().any(|x| touches(x, changed, view)),
        V::Map(map) => map.values().any(|x| touches(x, changed, view)),
        _ => false,
    }
}

/// The rows of a result.
fn page_rows(data: &Data) -> Vec<Values> {
    let ticker = Ticker::new();
    match data {
        Data::Maintained(state) => {
            let rows = state.pages().flat_map(|page| page.rows());
            let rows = rows.map(|(_, values)| {
                ticker.tick();
                values.clone()
            });
            rows.collect()
        }
        Data::Recomputed { rows, .. } => rows.to_vec(),
    }
}

/// [`page_rows`] in output form, comparable across kinds of result.
fn normal_rows(data: &Data, names: &NamesView) -> Vec<Values> {
    page_rows(data)
        .iter()
        .map(|r| state::normal(r, names))
        .collect()
}

/// Evaluates `text` on `snapshot` as a standing query with the default options (same as
/// [`StandingQuery::build`]).
pub fn standing_query(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<StandingQuery> {
    StandingQuery::build(snapshot, text, params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Graph;
    use crate::query::{links, query};

    #[test]
    fn standing_queries_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<StandingQuery>();
        check::<QueryChanges>();
    }

    /// What an update finds goes on from the trails that are there: a link for every new relationship, also if the
    /// chain grows node by node, for every match, group, and path with a name.
    #[test]
    fn matches_of_an_update_share_the_trails_that_are_there() {
        let n = 200;
        let mut g = Graph::directed();
        g.add_node("n000").unwrap();
        g.set_node_attr("n000", "k", 0).unwrap();
        let grow = |g: &mut Graph, i: usize| {
            g.add_node(&format!("n{i:03}")).unwrap();
            g.add_edge(&format!("n{:03}", i - 1), &format!("n{i:03}"), 1)
                .unwrap();
        };
        (1..=n).for_each(|i| grow(&mut g, i));
        let mut versions = vec![g.commit("chain")];
        for i in n + 1..=n + 40 {
            grow(&mut g, i);
            versions.push(g.commit("longer"));
        }
        for i in 0..40 {
            // Leaves beside the end, and a branch in the middle that brings three matches at once.
            let (end, middle) = (format!("n{:03}", n + 40), format!("n{:03}", 100 + i));
            for (from, to) in [
                (&end, "leaf"),
                (&middle, "x"),
                (&format!("x{i}"), "y"),
                (&format!("y{i}"), "z"),
            ] {
                g.add_node(&format!("{to}{i}")).unwrap();
                g.add_edge(from, &format!("{to}{i}"), 1).unwrap();
            }
            versions.push(g.commit("leaves"));
        }
        for (text, trails) in [
            ("MATCH (a {k: 0})-[*]->(b) RETURN b", 1),
            // The path and the list are the links of the key.
            ("MATCH p = (a {k: 0})-[*]->(b) RETURN p", 1),
            ("MATCH (a {k: 0})-[r*]->(b) RETURN r, tail(r)", 1),
            ("MATCH p = (a {k: 0})-[r*]->(b) RETURN r, p", 1),
            ("MATCH (a {k: 0})-[*]->(b) RETURN count(b)", 1),
            ("MATCH p = (a {k: 0})-[*]->(b) RETURN count(p), count(b)", 1),
            ("MATCH (a {k: 0})-[r*]->(b) RETURN count(r), count(b)", 1),
            (
                "MATCH p = (a {k: 0})-[*]->(b) RETURN p ORDER BY length(p) DESC",
                1,
            ),
            // A `WITH` has no key of its own, and the list of the stage before stays the same.
            (
                "MATCH (a {k: 0})-[r*]->(b) WITH r, b RETURN r ORDER BY size(r) DESC",
                1,
            ),
        ] {
            let before = links::probes::links();
            let mut moved = StandingQuery::build(&versions[0], text, &BTreeMap::new())
                .unwrap()
                .with_policy(UpdatePolicy::Dynamic);
            for (i, s) in versions.iter().enumerate().skip(1) {
                moved = moved.at(s).unwrap();
                assert_eq!(moved.mode(), UpdateMode::Incremental);
                let nodes = s.node_count() - 1;
                let held = links::probes::links() - before;
                assert_eq!(held, (trails * nodes) as isize, "{text}, version {i}");
            }
            assert_eq!(
                moved.result(),
                query(versions.last().unwrap(), text, &BTreeMap::new()).unwrap()
            );
            drop(moved);
            assert_eq!(links::probes::links(), before, "{text}");
        }
    }

    /// The key begins behind the first relationship of this pattern, and a path cannot: two chains.
    #[test]
    fn a_path_that_begins_before_the_trail_has_links_of_its_own() {
        let n = 200;
        let mut g = Graph::directed();
        g.add_node_with_attrs("n000", [("k", 0.into())]).unwrap();
        for i in 0..n {
            g.add_node(&format!("n{:03}", i + 1)).unwrap();
            g.add_edge(&format!("n{i:03}"), &format!("n{:03}", i + 1), 1)
                .unwrap();
        }
        let before = links::probes::links();
        let text = "MATCH p = (a {k: 0})-->(c)-[*0..]->(b) RETURN p";
        let built = StandingQuery::build(&g.commit(""), text, &BTreeMap::new()).unwrap();
        assert_eq!(built.row_count(), n);
        assert_eq!(links::probes::links() - before, (n + n - 1) as isize);
    }

    /// The matches of a chain hold a link for every relationship, not all of their trails.
    #[test]
    fn matches_share_the_beginnings_of_their_trails() {
        for n in [300, 600] {
            let mut g = Graph::directed();
            for i in 0..=n {
                g.add_node(&format!("n{i:03}")).unwrap();
            }
            for i in 0..n {
                g.add_edge(&format!("n{i:03}"), &format!("n{:03}", i + 1), 1)
                    .unwrap();
            }
            g.set_node_attr("n000", "k", 0).unwrap();
            let first = g.commit("");
            g.remove_edge(&format!("n{:03}", n - 1), &format!("n{n:03}"))
                .unwrap();
            let second = g.commit("");
            for (text, trails) in [
                ("MATCH (a {k: 0})-[*]->(b) RETURN b", 1),
                ("MATCH p = (a {k: 0})-[*]->(b) RETURN p", 1),
                ("MATCH (a {k: 0})-[r*]->(b) RETURN r", 1),
                (
                    "MATCH p = (a {k: 0})-[r*]->(b) RETURN r, relationships(p)",
                    1,
                ),
            ] {
                let before = links::probes::links();
                let built = StandingQuery::build(&first, text, &BTreeMap::new()).unwrap();
                assert_eq!(built.row_count(), n);
                let held = links::probes::links() - before;
                assert_eq!(held, (trails * n) as isize, "{text}");
                let moved = built
                    .with_policy(UpdatePolicy::Dynamic)
                    .at(&second)
                    .unwrap();
                assert_eq!(moved.mode(), UpdateMode::Incremental);
                assert_eq!(moved.row_count(), n - 1);
                assert_eq!(links::probes::links() - before, held, "{text}");
                drop((built, moved));
                assert_eq!(links::probes::links(), before, "{text}");
            }
        }
    }

    #[test]
    fn another_policy_shares_the_version() {
        let mut g = Graph::directed();
        g.add_node("hub").unwrap();
        let first = g.commit("");
        for i in 0..200 {
            let leaf = format!("n{i}");
            g.add_node(&leaf).unwrap();
            g.add_edge("hub", &leaf, 1).unwrap();
        }
        let second = g.commit("");
        for text in [
            "MATCH (a)-->(b) RETURN b",
            "MATCH (b) WHERE (b)<--() RETURN b",
        ] {
            let built = StandingQuery::build(&first, text, &BTreeMap::new()).unwrap();
            let moved = built.at(&second).unwrap();
            assert_eq!(moved.stats().added_rows, 200);
            for q in [built, moved] {
                assert_eq!(q.policy(), UpdatePolicy::Conservative);
                let other = q.with_policy(UpdatePolicy::Dynamic);
                assert_eq!(other.policy(), UpdatePolicy::Dynamic);
                assert!(Arc::ptr_eq(&q.inner, &other.inner), "{text}");
            }
        }
    }

    #[test]
    fn keys_follow_the_order_of_the_query() {
        let mut g = Graph::directed();
        // Interned in an order unlike the ID order.
        g.add_nodes(["z", "b", "a", "y"]).unwrap();
        g.add_edges([("a", "b", 1), ("b", "a", 1), ("z", "a", 1), ("a", "y", 1)])
            .unwrap();
        let s = g.commit("");
        for text in [
            "MATCH (x)--(y) RETURN x, y",
            "MATCH (x)-[r]-(y) RETURN x, r, y",
            "MATCH (x)-->(y)<--(z) RETURN x, y, z",
            "MATCH (x), (y) RETURN x, y",
        ] {
            let sq = StandingQuery::build(&s, text, &BTreeMap::new()).unwrap();
            assert!(sq.is_maintained());
            let fresh = super::super::query(&s, text, &BTreeMap::new()).unwrap();
            assert_eq!(sq.result(), fresh, "{text}");
        }
    }
}
