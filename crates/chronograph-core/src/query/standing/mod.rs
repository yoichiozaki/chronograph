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
//! * **Maintained**: one or more `MATCH` clauses of fixed-length patterns (relationship
//!   isomorphism included) with `WHERE`, and a `RETURN` with `DISTINCT`, aggregates,
//!   `ORDER BY`, `SKIP` and `LIMIT`. Node, edge, weight, attribute and label changes are
//!   followed; `degree` and its variants make a node's edges part of what a match reads.
//!   `count` and integer `sum` are maintained through counts; `min`, `max`, `avg`, `collect`,
//!   `DISTINCT` aggregates and `sum` of floats are recomputed for the groups whose matches
//!   changed. `ORDER BY`, `SKIP` and `LIMIT` are applied when the result is read.
//! * **Recomputed**: `OPTIONAL MATCH`, `UNWIND`, `WITH`, `UNION`, variable-length
//!   relationships, pattern predicates and `EXISTS` subqueries, and patterns with more than 128
//!   nodes and relationships in total. Such a query is evaluated from
//!   scratch on every version: [`StandingQuery::at`] reports [`UpdateMode::Rebuild`] with the
//!   construct as the reason, and [`StandingQuery::is_maintained`] is `false`.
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

mod pmap;
mod search;
mod shape;
mod state;
mod view;

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::QueryResult;
use super::analysis::has_aggregate;
use super::eval::Cx;
use super::exec::{self, Program};
use super::syntax::{self, Statement};
use crate::attrs::{Attrs, Value};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::symbols::NamesView;
use crate::version::{VersionId, VersionMeta, descendant_path};

use search::{Changed, KeyOrder, MatchKey, Search, Stop, Work};
use shape::{Keys, Reads, StepInfo};
use state::{Body, Ctx, Values};
use view::HandleView;

/// Options of a [`StandingQuery`], inherited by every version derived with
/// [`StandingQuery::at`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct StandingOptions {
    /// Which changes `at` maintains incrementally (see [`StandingQuery::at`]).
    pub policy: UpdatePolicy,
}

impl StandingOptions {
    /// The defaults: the conservative policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the update policy.
    pub fn with_policy(mut self, policy: UpdatePolicy) -> Self {
        self.policy = policy;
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
    /// Matches the delta queries found: lost in the previous version plus gained in the target.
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
    /// Nodes of the persistent result (rows, groups, members) an update copied from the
    /// previous version or allocated; every other node is shared with it. 0 for builds and
    /// rebuilds.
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
    stmt: Statement,
    columns: Vec<String>,
    /// The construct that makes the query recomputed, if any.
    unsupported: Option<&'static str>,
    reads: Reads,
    steps: Vec<StepInfo>,
    /// `SKIP` and `LIMIT` of the `RETURN`.
    page: (usize, Option<usize>),
    directed: bool,
}

/// The result of one version.
enum Data {
    Maintained(Body),
    /// Evaluated from scratch, with the reason (rows as values, in the query's order).
    Recomputed {
        rows: Vec<Values>,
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
    policy: UpdatePolicy,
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

/// A query maintained across versions (see the [module documentation](self)). Immutable;
/// cloning is `O(1)`.
#[derive(Clone)]
pub struct StandingQuery {
    inner: Arc<Inner>,
}

impl fmt::Debug for StandingQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandingQuery")
            .field("version_id", &self.version_id())
            .field("rows", &self.row_count())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

/// The parts of a planned maintained query that a build or an update reads.
fn context<'p>(
    query: &Compiled,
    program: &'p Program<'_>,
    ret: &'p exec::ProjectOp,
    names: NamesView,
) -> Ctx<'p> {
    let layout = &program.parts[0].layouts[0];
    let aggs = if ret.aggregating {
        shape::aggregate_calls(ret)
            .into_iter()
            .map(|e| (e, shape::classify(e)))
            .collect()
    } else {
        Vec::new()
    };
    Ctx {
        ret,
        slots: &layout.slots,
        width: layout.width(),
        aggs,
        grouped: ret.aggregating || ret.distinct,
        global: ret.aggregating && ret.items.iter().all(|(e, _)| has_aggregate(e)),
        keys: KeyOrder::new(names, &query.steps),
    }
}

/// Evaluates a maintained query on `snapshot` with the standing matcher.
fn maintained(query: &Compiled, snapshot: &Snapshot) -> std::result::Result<(Body, u64), Stop> {
    let program = exec::plan(&query.stmt, &query.params)?;
    let (matches, ret) = shape::operators(&program);
    let names = snapshot.names();
    let view = HandleView {
        state: snapshot.state(),
        names: &names,
        directed: query.directed,
    };
    let cx = Cx {
        view: &view,
        params: &query.params,
        program: Some(&program),
    };
    let ctx = context(query, &program, ret, names.clone());
    let mut work = Work {
        done: 0,
        budget: u64::MAX,
        seeds: 0,
    };
    let mut found = Vec::new();
    Search::new(&cx, &matches, &query.steps, ctx.slots, ctx.width, &mut work).all(
        &mut |key: MatchKey, row: &exec::Row| {
            found.push((key, row.clone()));
            Ok(())
        },
    )?;
    let body = Body::build(&ctx, &cx, found)?;
    Ok((body, work.done))
}

/// The rows of a fresh query on `snapshot`, as values.
fn fresh(query: &Compiled, snapshot: &Snapshot) -> Result<Vec<Values>> {
    let result = exec::run(snapshot, &query.stmt, &query.params)?;
    Ok(result
        .rows
        .iter()
        .map(|row| row.iter().map(super::value::V::from_value).collect())
        .collect())
}

/// A full evaluation of `query` on `snapshot`: maintained if possible, otherwise from scratch
/// with the reason. Returns the data and the matching work.
fn evaluate(query: &Compiled, snapshot: &Snapshot) -> Result<(Data, u64)> {
    if let Some(what) = query.unsupported {
        let reason = format!(
            "the query uses {what}, which standing queries evaluate from scratch on every version"
        );
        let rows = fresh(query, snapshot)?;
        return Ok((Data::Recomputed { rows, reason }, 0));
    }
    match maintained(query, snapshot) {
        Ok((body, work)) => Ok((Data::Maintained(body), work)),
        Err(Stop::Fail(_)) | Err(Stop::Budget) => {
            // The query's own evaluation reports the error it meets first; if it meets none
            // (the error is in a row after its SKIP and LIMIT page), every version is
            // evaluated from scratch until a full evaluation succeeds again.
            let rows = fresh(query, snapshot)?;
            let reason = "a row that the query skips (after its SKIP and LIMIT page) raises an \
                          error, so the standing query evaluates every version from scratch"
                .to_string();
            Ok((Data::Recomputed { rows, reason }, 0))
        }
    }
}

/// The first change on `path` that the conservative policy does not maintain: a removed node
/// or edge, or a changed weight or attribute that the query reads.
fn first_removal(path: &[&VersionMeta], names: &NamesView, reads: &Reads) -> Option<String> {
    for meta in path {
        let version = meta.id();
        let delta = &meta.delta;
        let mut added_nodes = HashSet::new();
        for c in delta.nodes.iter() {
            if c.before && !c.after {
                return Some(format!(
                    "node {:?} removed in version {version}",
                    names.get(c.node)
                ));
            }
            if c.after {
                added_nodes.insert(c.node);
            }
        }
        let mut added_edges = HashSet::new();
        for c in delta.edges.iter() {
            let what = match (c.before, c.after) {
                (Some(_), None) => "removed",
                (Some(b), Some(a)) if a != b && reads.weights => "reweighted",
                (None, Some(_)) => {
                    added_edges.insert((c.u, c.v));
                    continue;
                }
                _ => continue,
            };
            return Some(format!(
                "edge ({:?}, {:?}) {what} in version {version}",
                names.get(c.u),
                names.get(c.v)
            ));
        }
        for c in delta.node_attrs().iter() {
            if reads.node_keys.reads(&c.key) && !added_nodes.contains(&c.node) {
                return Some(format!(
                    "attribute {:?} of node {:?} changed in version {version}",
                    &*c.key,
                    names.get(c.node)
                ));
            }
        }
        for c in delta.edge_attrs().iter() {
            if reads.edge_keys.reads(&c.key) && !added_edges.contains(&(c.u, c.v)) {
                return Some(format!(
                    "attribute {:?} of edge ({:?}, {:?}) changed in version {version}",
                    &*c.key,
                    names.get(c.u),
                    names.get(c.v)
                ));
            }
        }
    }
    None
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
    let (a, b) = (old.state(), new.state());
    let names = new.names();
    let nodes = nodes
        .into_iter()
        .filter(|&h| match (a.contains(h), b.contains(h)) {
            (true, true) => {
                attrs_differ(a.node_attr_map(h), b.node_attr_map(h), &reads.node_keys)
                    || (reads.degrees && degrees(a, h) != degrees(b, h))
            }
            (x, y) => x != y,
        });
    let edges = edges.into_iter().filter(|&(u, v)| {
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
    Changed::new(nodes.collect(), edges.collect())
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
        super::check_params(params)?;
        let stmt = syntax::parse(text, true)?;
        let directed = snapshot.is_directed();
        let unsupported = shape::unsupported(&stmt);
        let (columns, steps, page) = {
            let program = exec::plan(&stmt, params)?;
            let (steps, page) = if unsupported.is_none() {
                let (_, ret) = shape::operators(&program);
                (shape::steps(&program, directed), ret.page)
            } else {
                (Vec::new(), (0, None))
            };
            (program.columns.clone(), steps, page)
        };
        let reads = Reads::of(&stmt);
        let query = Arc::new(Compiled {
            text: text.to_owned(),
            params: params.clone(),
            stmt,
            columns,
            unsupported,
            reads,
            steps,
            page,
            directed,
        });
        let (data, work) = evaluate(&query, snapshot)?;
        let mut stats = StandingStats::new(UpdateMode::Build);
        stats.work = work;
        let me = Inner {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            parent: None,
            query,
            snapshot: snapshot.clone(),
            policy: options.policy,
            data,
            delta: None,
            stats,
            fresh_work: work,
        };
        let mut out = StandingQuery {
            inner: Arc::new(me),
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
    /// An update finds the matches lost on the previous version and gained on the target with
    /// delta queries seeded at the changed elements. One whose work exceeds the work of the
    /// last full evaluation in this query's history (at least 4096 units) stops and rebuilds
    /// with the reason; a query that standing queries do not maintain is evaluated from
    /// scratch (mode `Rebuild`, the construct as the reason). Errors like [`super::query`] on
    /// the target, and the standing query is unchanged.
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let inner = &self.inner;
        let me = &inner.snapshot;
        if !me.same_lineage(target) {
            return Err(Error::UnrelatedLineage);
        }
        if me.same_version(target) {
            return Ok(self.clone());
        }
        let path =
            descendant_path(me.meta(), target.meta()).ok_or_else(|| Error::NotDescendant {
                from: me.version_id().to_string(),
                to: target.version_id().to_string(),
            })?;
        let query = &inner.query;
        let changed = changed(me, target, &path, &query.reads);
        let mut stats = StandingStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        stats.changed_nodes = changed.nodes.len() as u64;
        stats.changed_edges = changed.edges.len() as u64;
        let body = match &inner.data {
            Data::Recomputed { reason, .. } => {
                let reason = format!("the previous version was evaluated from scratch: {reason}");
                return self.rebuild(target, stats, reason);
            }
            Data::Maintained(body) => body,
        };
        if inner.policy == UpdatePolicy::Conservative
            && let Some(reason) = first_removal(&path, &target.names(), &query.reads)
        {
            return self.rebuild(target, stats, reason);
        }
        let budget = inner.fresh_work.max(MIN_BUDGET);
        match self.update(body, target, &changed, budget, &mut stats) {
            Ok(next) => Ok(next),
            Err(Stop::Budget) => {
                let reason = format!(
                    "the update's work exceeded its budget of {budget} units (the work of the \
                     last full evaluation, at least {MIN_BUDGET})"
                );
                self.rebuild(target, stats, reason)
            }
            Err(Stop::Fail(e)) => {
                // A fresh evaluation raises the error itself (the update evaluates what a fresh
                // evaluation would); if it does not, its result is used.
                let reason =
                    format!("the update met an error that a full evaluation does not: {e}");
                self.rebuild(target, stats, reason)
            }
        }
    }

    fn update(
        &self,
        body: &Body,
        target: &Snapshot,
        changed: &Changed,
        budget: u64,
        stats: &mut StandingStats,
    ) -> std::result::Result<Self, Stop> {
        let inner = &self.inner;
        let query = &inner.query;
        let program = exec::plan(&query.stmt, &query.params)?;
        let (matches, ret) = shape::operators(&program);
        let names = target.names();
        let old_view = HandleView {
            state: inner.snapshot.state(),
            names: &names,
            directed: query.directed,
        };
        let new_view = HandleView {
            state: target.state(),
            names: &names,
            directed: query.directed,
        };
        let old_cx = Cx {
            view: &old_view,
            params: &query.params,
            program: Some(&program),
        };
        let new_cx = Cx {
            view: &new_view,
            params: &query.params,
            program: Some(&program),
        };
        let ctx = context(query, &program, ret, names.clone());
        let mut work = Work {
            done: 0,
            budget,
            seeds: 0,
        };
        let mut lost = Vec::new();
        let mut gained = Vec::new();
        let first = Search::new(
            &old_cx,
            &matches,
            &query.steps,
            ctx.slots,
            ctx.width,
            &mut work,
        )
        .delta(changed, &mut |key: MatchKey, row: &exec::Row| {
            lost.push((key, row.clone()));
            Ok(())
        });
        let searched = match first {
            Ok(()) => Search::new(
                &new_cx,
                &matches,
                &query.steps,
                ctx.slots,
                ctx.width,
                &mut work,
            )
            .delta(changed, &mut |key: MatchKey, row: &exec::Row| {
                gained.push((key, row.clone()));
                Ok(())
            }),
            Err(e) => Err(e),
        };
        stats.work += work.done;
        stats.seeds += work.seeds;
        searched?;
        stats.delta_rows = (lost.len() + gained.len()) as u64;
        let (body, moves) = body.update(&ctx, &old_cx, &new_cx, lost, gained)?;
        stats.copied_blocks = moves.copies;
        stats.affected_groups = moves.groups;
        let (added, removed) = if query.page == (0, None) {
            let normal = |rows: &[(state::OutKey, Values)]| -> Vec<Values> {
                rows.iter().map(|(_, r)| state::normal(r, &names)).collect()
            };
            state::difference(&normal(&moves.removed), &normal(&moves.added))
        } else {
            let old = normal_rows(&self.inner.data, query.page, &names);
            let new = normal_rows(&Data::Maintained(body.clone()), query.page, &names);
            state::difference(&old, &new)
        };
        stats.added_rows = added.len() as u64;
        stats.removed_rows = removed.len() as u64;
        Ok(StandingQuery {
            inner: Arc::new(Inner {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                parent: Some(inner.id),
                query: query.clone(),
                snapshot: target.clone(),
                policy: inner.policy,
                data: Data::Maintained(body),
                delta: Some((added, removed)),
                stats: stats.clone(),
                fresh_work: inner.fresh_work,
            }),
        })
    }

    fn rebuild(&self, target: &Snapshot, mut stats: StandingStats, reason: String) -> Result<Self> {
        let inner = &self.inner;
        let (data, work) = evaluate(&inner.query, target)?;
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
        let old = normal_rows(&inner.data, inner.query.page, &names);
        let new = normal_rows(&data, inner.query.page, &names);
        let (added, removed) = state::difference(&old, &new);
        stats.added_rows = added.len() as u64;
        stats.removed_rows = removed.len() as u64;
        let fresh_work = if matches!(data, Data::Maintained(_)) {
            work
        } else {
            inner.fresh_work
        };
        Ok(StandingQuery {
            inner: Arc::new(Inner {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                parent: Some(inner.id),
                query: inner.query.clone(),
                snapshot: target.clone(),
                policy: inner.policy,
                data,
                delta: Some((added, removed)),
                stats,
                fresh_work,
            }),
        })
    }

    /// The rows that appeared (`added`) and disappeared (`removed`) from this version's result
    /// to `other`'s, as a multiset difference: a row that occurs twice in one result and once
    /// in the other counts once. Rows compare by exact value (integers and floats differ,
    /// floats by their bits) and are listed in the fixed order of [`QueryChanges`], so a row
    /// that only moves within an ordered result is not a change; for a query with `SKIP` or
    /// `LIMIT` the results are its pages. `other` must be a version of the same query (text
    /// and parameters; `InvalidArgument` otherwise) in the same lineage (`UnrelatedLineage`):
    /// any version, sibling or ancestor. `O(c log c)` for `c` changed rows from a version to
    /// one that [`StandingQuery::at`] derived from it or back, `O(r log r)` for `r` rows
    /// otherwise.
    pub fn changes(&self, other: &StandingQuery) -> Result<QueryChanges> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if a.query.text != b.query.text || a.query.params != b.query.params {
            return Err(Error::InvalidArgument(
                "changes() compares two versions of one standing query: the texts or the \
                 parameters differ"
                    .into(),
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
            let old = normal_rows(&a.data, a.query.page, &names);
            let new = normal_rows(&b.data, b.query.page, &names);
            state::difference(&old, &new)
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
    /// (this one for the first) to [`StandingQuery::at`] that version. Errors like `at`.
    pub fn timeline(&self, versions: &[Snapshot]) -> Result<Vec<QueryChanges>> {
        let mut current = self.clone();
        let mut out = Vec::with_capacity(versions.len());
        for v in versions {
            let next = current.at(v)?;
            out.push(current.changes(&next)?);
            current = next;
        }
        Ok(out)
    }

    /// The result: equal to [`super::query`] of the text on this version. `O(rows)` (plus
    /// `O(log n)` to reach a `SKIP`).
    pub fn result(&self) -> QueryResult {
        let names = self.inner.snapshot.names();
        let rows = page_rows(&self.inner.data, self.inner.query.page)
            .iter()
            .map(|r| r.iter().map(|v| state::output(v, &names)).collect())
            .collect();
        QueryResult {
            columns: self.inner.query.columns.clone(),
            rows,
        }
    }

    /// Number of rows of the result. `O(1)`.
    pub fn row_count(&self) -> usize {
        match &self.inner.data {
            Data::Maintained(body) => {
                let (skip, limit) = self.inner.query.page;
                let n = body.out.len().saturating_sub(skip);
                limit.map_or(n, |l| n.min(l))
            }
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

    /// The query's parameters.
    pub fn params(&self) -> &BTreeMap<String, Value> {
        &self.inner.query.params
    }

    /// Whether [`StandingQuery::at`] maintains this result incrementally (`false` for a query
    /// whose constructs standing queries evaluate from scratch on every version, and while a
    /// maintained evaluation raises an error that the query skips).
    pub fn is_maintained(&self) -> bool {
        matches!(self.inner.data, Data::Maintained(_))
    }

    /// The same standing query with another update policy for future [`StandingQuery::at`]
    /// calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        StandingQuery {
            inner: Arc::new(Inner {
                id: inner.id,
                parent: inner.parent,
                query: inner.query.clone(),
                snapshot: inner.snapshot.clone(),
                policy,
                data: match &inner.data {
                    Data::Maintained(body) => Data::Maintained(body.clone()),
                    Data::Recomputed { rows, reason } => Data::Recomputed {
                        rows: rows.clone(),
                        reason: reason.clone(),
                    },
                },
                delta: inner.delta.clone(),
                stats: inner.stats.clone(),
                fresh_work: inner.fresh_work,
            }),
        }
    }

    /// Update policy.
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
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
                let (total, shared) = a.out.shared_nodes(&b.out);
                (shared, total)
            }
            _ => (0, 0),
        }
    }
}

/// The rows of the page of a result.
fn page_rows(data: &Data, page: (usize, Option<usize>)) -> Vec<Values> {
    match data {
        Data::Maintained(body) => body
            .out
            .iter_from(page.0)
            .take(page.1.unwrap_or(usize::MAX))
            .map(|(_, v)| v.clone())
            .collect(),
        Data::Recomputed { rows, .. } => rows.clone(),
    }
}

/// [`page_rows`] in output form, comparable across kinds of result.
fn normal_rows(data: &Data, page: (usize, Option<usize>), names: &NamesView) -> Vec<Values> {
    page_rows(data, page)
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

    #[test]
    fn standing_queries_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<StandingQuery>();
        check::<QueryChanges>();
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
