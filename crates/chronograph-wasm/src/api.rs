//! The session state (snapshot, index and program handles) and the operations of the protocol.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;

use chronograph_core::lp::LinearProgram;
use chronograph_core::ontology::Reasoner;
use chronograph_core::query::{ColumnKind, ExplainOptions, column_kinds, explain_with};
use chronograph_core::{
    Attrs, Components, ConnectivityOptions, CoreNumbers, Direction, Dominators, Error, Graph,
    MaxFlow, MergeOptions, Nodes, PageRankIndex, PlanStep, QueryOptions, QueryPlan, Resolution,
    SNAPSHOT_FORMAT_VERSION, Savepoint, ShortestPaths, Snapshot, SpanningForest, SsspOptions,
    StrongComponents, Times, Triangles, UpdateMode, UpdatePolicy, VERSION, Value, ValueChange,
    VersionId, amend_with, common_ancestor, diff, diff_by_content, execute_with, merge_bases,
    merge_changes_with, merge_with, query_with, rebase_with, revert_with,
};

use crate::args::{Args, What};
use crate::convert::{
    ApiError, Decisions, WriteValue, base64_decode, base64_encode, diff_json, float, int, map_json,
    read_attrs, read_diff, read_int, read_params, type_name, typed_value_json, uint, value_json,
};
use crate::json::{self, Json, obj};
use crate::{analytics, datalog, exact, library, ontology, standing, stream};

/// An incremental index held by the session.
pub(crate) enum Index {
    Paths(ShortestPaths),
    Components(Components),
    PageRank(PageRankIndex),
    StrongComponents(StrongComponents),
    Triangles(Triangles),
    CoreNumbers(CoreNumbers),
    MaxFlow(MaxFlow),
    SpanningForest(SpanningForest),
    Dominators(Dominators),
    Datalog(chronograph_core::Datalog),
    Standing(chronograph_core::StandingQuery),
    StandingSparql(chronograph_core::sparql::StandingQuery),
    Shacl(chronograph_core::shacl::Validator),
    Reasoner(Reasoner),
}

impl Index {
    /// The index for `target`, a descendant of this index's version.
    pub(crate) fn at(&self, target: &Snapshot) -> Result<Index, ApiError> {
        Ok(match self {
            Index::Paths(p) => Index::Paths(p.at(target)?),
            Index::Components(c) => Index::Components(c.at(target)?),
            Index::PageRank(p) => Index::PageRank(p.at(target)?),
            Index::StrongComponents(c) => Index::StrongComponents(c.at(target)?),
            Index::Triangles(t) => Index::Triangles(t.at(target)?),
            Index::CoreNumbers(c) => Index::CoreNumbers(c.at(target)?),
            Index::MaxFlow(f) => Index::MaxFlow(f.at(target)?),
            Index::SpanningForest(f) => Index::SpanningForest(f.at(target)?),
            Index::Dominators(d) => Index::Dominators(d.at(target)?),
            Index::Datalog(d) => Index::Datalog(d.at(target)?),
            Index::Standing(q) => Index::Standing(crate::standing::at(q, target)?),
            Index::StandingSparql(q) => {
                Index::StandingSparql(q.at(target).map_err(|e| query_error(q.text(), e))?)
            }
            Index::Shacl(v) => Index::Shacl(v.at(target)?),
            Index::Reasoner(r) => Index::Reasoner(r.at(target)?),
        })
    }

    /// The version the index describes.
    fn snapshot(&self) -> &Snapshot {
        match self {
            Index::Paths(p) => p.snapshot(),
            Index::Components(c) => c.snapshot(),
            Index::PageRank(p) => p.snapshot(),
            Index::StrongComponents(c) => c.snapshot(),
            Index::Triangles(t) => t.snapshot(),
            Index::CoreNumbers(c) => c.snapshot(),
            Index::MaxFlow(f) => f.snapshot(),
            Index::SpanningForest(f) => f.snapshot(),
            Index::Dominators(d) => d.snapshot(),
            Index::Datalog(d) => d.snapshot(),
            Index::Standing(q) => q.snapshot(),
            Index::StandingSparql(q) => q.snapshot(),
            Index::Shacl(v) => v.snapshot(),
            Index::Reasoner(r) => r.snapshot(),
        }
    }

    /// How the index was last derived.
    pub(crate) fn mode(&self) -> UpdateMode {
        match self {
            Index::Paths(p) => p.mode(),
            Index::Components(c) => c.mode(),
            Index::PageRank(p) => p.mode(),
            Index::StrongComponents(c) => c.mode(),
            Index::Triangles(t) => t.mode(),
            Index::CoreNumbers(c) => c.mode(),
            Index::MaxFlow(f) => f.mode(),
            Index::SpanningForest(f) => f.mode(),
            Index::Dominators(d) => d.mode(),
            Index::Datalog(d) => d.mode(),
            Index::Standing(q) => q.mode(),
            Index::StandingSparql(q) => q.mode(),
            Index::Shacl(v) => v.mode(),
            Index::Reasoner(r) => r.mode(),
        }
    }
}

/// What an operation produced, registered in the session only after the request passed every
/// check (so a rejected request never leaks a handle).
enum Out {
    Value(Json),
    Snapshot(Snapshot),
    /// A snapshot with the same content as another one (a commit without edits), whose digest is
    /// therefore the other's, usually already computed.
    SameContent(Snapshot, Snapshot),
    MaybeSnapshot(Option<Snapshot>),
    /// The snapshot committed by `execute` (with its parent when nothing changed, whose digest
    /// it shares) and the statement's result, added to the summary.
    Executed(Snapshot, Option<Snapshot>, Vec<(String, Json)>),
    /// The last version of a stream of commits, with the indexes moved along.
    Advanced(stream::Advanced),
    Index(Index),
    /// A linear program: a new one, or what the one with this handle becomes.
    Program(Option<u64>, LinearProgram),
    /// Snapshots, indexes and programs.
    Release(Vec<u64>, Vec<u64>, Vec<u64>),
}

/// The state of one module instance: immutable snapshots, incremental indexes and linear programs
/// addressed by integer handles, and the request dispatcher.
///
/// Every request is a JSON object with an `"op"` field; every response is `{"ok": result}` or
/// `{"error": {"name", "kind", "message", ...details}}`. The repository's `docs/wasm.md`
/// documents the operations. Handles are never reused, so a released or unknown handle is an
/// error (`HandleError`) rather than a different object. A request that fails leaves no trace:
/// later requests do the same work and return the same results as without it.
///
/// ```
/// use chronograph_wasm::Session;
///
/// let mut s = Session::new();
/// let created = s.handle(
///     r#"{"op":"create","directed":false,"message":"v1",
///        "edits":[{"op":"add_node","id":"a"},{"op":"add_node","id":"b"},
///                 {"op":"add_edge","u":"a","v":"b","weight":3}]}"#,
/// );
/// assert!(created.starts_with(r#"{"ok":{"snapshot":1,"#));
/// let path = s.handle(
///     r#"{"op":"run","snapshot":1,"algorithm":"shortest_path_length",
///        "args":{"source":"a","target":"b"}}"#,
/// );
/// assert_eq!(path, r#"{"ok":3}"#);
/// ```
#[derive(Default)]
pub struct Session {
    next: u64,
    snapshots: BTreeMap<u64, Snapshot>,
    indexes: BTreeMap<u64, Index>,
    programs: BTreeMap<u64, LinearProgram>,
    /// While a request is answered: the lineages it reads, as they were before.
    savepoint: RefCell<Option<Savepoint>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("snapshots", &self.snapshots.len())
            .field("indexes", &self.indexes.len())
            .field("programs", &self.programs.len())
            .finish()
    }
}

/// The error for a field that holds no live handle; `handle` is what it holds, if it is one at all.
pub(crate) fn handle_error(field: String, handle: Option<u64>) -> ApiError {
    let mut e = ApiError::request(match handle {
        Some(h) => format!("{field}: {h} is not a live handle"),
        None => format!("{field} must be a handle"),
    });
    e.name = "HandleError";
    e.kind = "NotFound";
    e
}

fn opt_str_json(s: Option<String>) -> Json {
    s.map_or(Json::Null, Json::Str)
}

pub(crate) fn opt_int(x: Option<i64>) -> Json {
    x.map_or(Json::Null, |x| int(i128::from(x)))
}

#[cfg(test)]
thread_local! {
    /// Content digests computed by this thread's sessions (tests check what skips them).
    static DIGESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn digests_computed() -> usize {
    DIGESTS.with(std::cell::Cell::get)
}

/// The content digest of `s`: one pass over every node, edge and attribute the first time
/// (cached in the snapshot afterwards).
fn digest(s: &Snapshot) -> Json {
    #[cfg(test)]
    DIGESTS.with(|n| n.set(n.get() + 1));
    Json::Str(s.content_digest_hex())
}

/// The metadata of a snapshot (without its handle); `digest` is `null` when it was not asked for.
fn info(s: &Snapshot, digest: Json) -> Vec<(String, Json)> {
    [
        ("version", Json::Str(s.version_id().to_string())),
        ("parent", opt_str_json(s.parent_id().map(|p| p.to_string()))),
        ("depth", uint(u128::from(s.depth()))),
        ("message", Json::Str(s.message().to_string())),
        ("timestamp", opt_int(s.timestamp())),
        ("directed", Json::Bool(s.is_directed())),
        ("multigraph", Json::Bool(s.is_multigraph())),
        ("nodes", uint(s.node_count() as u128)),
        ("edges", uint(s.edge_count() as u128)),
        ("digest", digest),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn summary(handle: u64, s: &Snapshot, digest: Json) -> Json {
    let mut entries = vec![("snapshot".to_string(), uint(u128::from(handle)))];
    entries.extend(info(s, digest));
    Json::Obj(entries)
}

/// How a request wants attribute values: plain, or with `"typed": true` as in change sets, where
/// JavaScript can tell an integral float from an integer.
fn values(a: &Args) -> Result<WriteValue, ApiError> {
    Ok(if a.bool_or("typed", false)? {
        typed_value_json
    } else {
        value_json
    })
}

/// How a request brings changes together: whether nodes follow from their edges (`"implied_nodes":
/// true`), and what becomes of conflicts (`"resolve"`: a side, or a list of decisions).
fn options(a: &Args) -> Result<MergeOptions<'static>, ApiError> {
    let nodes = if a.bool_or("implied_nodes", false)? {
        Nodes::Implied
    } else {
        Nodes::Explicit
    };
    let options = MergeOptions::from(nodes);
    Ok(match a.opt("resolve") {
        None | Some(Json::Null) => options,
        Some(Json::Str(side)) if side == "ours" => options.with_resolution(Resolution::Ours),
        Some(Json::Str(side)) if side == "theirs" => options.with_resolution(Resolution::Theirs),
        Some(Json::Arr(items)) => {
            let decisions = Decisions::read(items)?;
            options.with_resolver(move |conflict| Ok(decisions.about(conflict)))
        }
        Some(_) => {
            return Err(ApiError::request(
                "resolve must be \"ours\", \"theirs\" or a list of decisions",
            ));
        }
    })
}

/// What becomes of the timestamps of replayed commits (`"times"`).
fn times(a: &Args) -> Result<Times, ApiError> {
    match a.str_or("times", "keep")? {
        "keep" => Ok(Times::Keep),
        "move" => Ok(Times::Move),
        other => Err(ApiError::request(format!(
            "{} must be \"keep\" or \"move\", not {other:?}",
            a.field("times")
        ))),
    }
}

/// What a history lists: per commit that changed something, the state before and after it.
fn changes_json<T>(changes: Vec<(VersionId, T, T)>, state: impl Fn(T) -> Json) -> Json {
    let entries = changes.into_iter().map(|(version, before, after)| {
        obj([
            ("version", Json::Str(version.to_string())),
            ("before", state(before)),
            ("after", state(after)),
        ])
    });
    Json::Arr(entries.collect())
}

fn content(s: &Snapshot, write: WriteValue) -> Result<Json, ApiError> {
    let nodes = s
        .nodes_with_attrs()
        .into_iter()
        .map(|(id, attrs)| {
            obj([
                ("id", Json::Str(id.to_string())),
                ("attrs", map_json(&attrs, write)),
            ])
        })
        .collect();
    let edges = s
        .edges_with_attrs()
        .into_iter()
        .map(|(u, v, w, attrs)| {
            obj([
                ("u", Json::Str(u.to_string())),
                ("v", Json::Str(v.to_string())),
                ("weight", uint(u128::from(w))),
                ("attrs", map_json(&attrs, write)),
            ])
        })
        .collect();
    let mut entries = vec![
        ("directed".to_string(), Json::Bool(s.is_directed())),
        ("multigraph".to_string(), Json::Bool(s.is_multigraph())),
        ("nodes".to_string(), Json::Arr(nodes)),
        ("edges".to_string(), Json::Arr(edges)),
    ];
    if s.is_multigraph() {
        let parallel = s
            .parallel_edges()?
            .into_iter()
            .map(|e| {
                obj([
                    ("u", Json::Str(e.u.to_string())),
                    ("v", Json::Str(e.v.to_string())),
                    ("key", Json::Str(e.key.to_string())),
                    ("weight", uint(u128::from(e.weight))),
                    ("attrs", map_json(&e.attrs, write)),
                ])
            })
            .collect();
        entries.push(("parallel".to_string(), Json::Arr(parallel)));
    }
    Ok(Json::Obj(entries))
}

/// Applies the `edits` list of a request, or of entry `commit` of `advance`, to a fresh
/// workspace. An error names the index of the failing edit; the caller then drops the
/// workspace, so a request applies all edits or none.
pub(crate) fn edit(g: &mut Graph, a: &Args, commit: Option<usize>) -> Result<(), ApiError> {
    let Some(edits) = a.opt("edits") else {
        return Ok(());
    };
    let Json::Arr(items) = edits else {
        return Err(ApiError::request(format!(
            "{} must be an array, not {}",
            a.field("edits"),
            type_name(edits)
        )));
    };
    let mut done = 0;
    for run in items.chunk_by(|a, b| adds_parallel_edge(a) && adds_parallel_edge(b)) {
        if run.len() == 1 || !add_parallel_edges(g, run) {
            for (i, item) in (done..).zip(run) {
                apply_edit(g, item, What::Edit(commit, i))
                    .map_err(|e| e.with("index", uint(i as u128)))?;
            }
        }
        done += run.len();
    }
    Ok(())
}

fn adds_parallel_edge(item: &Json) -> bool {
    matches!(item.get("op"), Some(Json::Str(op)) if op == "add_parallel_edge")
}

/// Applies consecutive `add_parallel_edge` edits as one batch, which writes every pair of nodes
/// once. `false`, with `g` unchanged, if one of them is invalid: applied one at a time they give
/// the error and its index.
fn add_parallel_edges(g: &mut Graph, run: &[Json]) -> bool {
    let read = |item| {
        let a = Args::new(item, "edit")?;
        a.str("op")?;
        parallel_edge(&a)
    };
    let edges: Result<Vec<ParallelEdge<'_>>, ApiError> = run.iter().map(read).collect();
    edges.is_ok_and(|edges| g.add_parallel_edges(edges).is_ok())
}

/// `(u, v, key, weight, attributes)` of an `add_parallel_edge` edit.
type ParallelEdge<'a> = (&'a str, &'a str, Option<&'a str>, u64, Vec<(String, Value)>);

fn parallel_edge<'a>(a: &Args<'a>) -> Result<ParallelEdge<'a>, ApiError> {
    let (u, v, key) = (a.str("u")?, a.str("v")?, a.opt_str("key")?);
    let (w, attrs) = (a.u64("weight")?, edit_attrs(a)?);
    a.finish()?;
    Ok((u, v, key, w, attrs))
}

fn edit_attrs(a: &Args) -> Result<Vec<(String, Value)>, ApiError> {
    a.opt("attrs")
        .map(|j| read_attrs(j, &a.field("attrs")))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn apply_edit(g: &mut Graph, item: &Json, what: What) -> Result<(), ApiError> {
    let a = Args::new(item, what)?;
    let attrs = edit_attrs;
    match a.str("op")? {
        "add_node" => {
            let (id, attrs) = (a.str("id")?, attrs(&a)?);
            a.finish()?;
            g.add_node_with_attrs(id, attrs)?;
        }
        "remove_node" => {
            let id = a.str("id")?;
            a.finish()?;
            g.remove_node(id)?;
        }
        "add_edge" => {
            let (u, v, w, attrs) = (a.str("u")?, a.str("v")?, a.u64("weight")?, attrs(&a)?);
            a.finish()?;
            g.add_edge_with_attrs(u, v, w, attrs)?;
        }
        "remove_edge" => {
            let (u, v) = (a.str("u")?, a.str("v")?);
            a.finish()?;
            g.remove_edge(u, v)?;
        }
        "set_weight" => {
            let (u, v, w) = (a.str("u")?, a.str("v")?, a.u64("weight")?);
            a.finish()?;
            g.set_weight(u, v, w)?;
        }
        "set_node_attr" => {
            let (id, key) = (a.str("id")?, a.str("key")?);
            let value = crate::convert::read_value(a.req("value")?, &a.field("value"))?;
            a.finish()?;
            g.set_node_attr(id, key, value)?;
        }
        "remove_node_attr" => {
            let (id, key) = (a.str("id")?, a.str("key")?);
            a.finish()?;
            g.remove_node_attr(id, key)?;
        }
        "set_edge_attr" => {
            let (u, v, key) = (a.str("u")?, a.str("v")?, a.str("key")?);
            let value = crate::convert::read_value(a.req("value")?, &a.field("value"))?;
            a.finish()?;
            g.set_edge_attr(u, v, key, value)?;
        }
        "remove_edge_attr" => {
            let (u, v, key) = (a.str("u")?, a.str("v")?, a.str("key")?);
            a.finish()?;
            g.remove_edge_attr(u, v, key)?;
        }
        "add_parallel_edge" => {
            let (u, v, key, w, attrs) = parallel_edge(&a)?;
            g.add_parallel_edge(u, v, key, w, attrs)?;
        }
        "set_parallel_edge" => {
            let (u, v, key) = (a.str("u")?, a.str("v")?, a.str("key")?);
            let mut weight = a.opt("weight").map(|_| a.u64("weight")).transpose()?;
            let mut attrs = a.opt("attrs").map(|_| attrs(&a)).transpose()?;
            a.finish()?;
            if weight.is_none() || attrs.is_none() {
                // What the edit does not name stays as it is, like in Python.
                let mut edges = g.parallel_edges_between(u, v)?.into_iter();
                if let Some(edge) = edges.find(|e| *e.key == *key) {
                    let now = edge.attrs.iter().map(|(k, x)| (k.to_string(), x.clone()));
                    weight.get_or_insert(edge.weight);
                    attrs.get_or_insert_with(|| now.collect());
                }
            }
            let (weight, attrs) = (weight.unwrap_or_default(), attrs.unwrap_or_default());
            g.set_parallel_edge(u, v, key, weight, attrs)?;
        }
        "remove_parallel_edge" => {
            let (u, v, key) = (a.str("u")?, a.str("v")?, a.str("key")?);
            a.finish()?;
            g.remove_parallel_edge(u, v, key)?;
        }
        other => {
            return Err(ApiError::request(format!(
                "{}: unknown edit {other:?}",
                a.what()
            )));
        }
    }
    Ok(())
}

pub(crate) fn commit(
    g: &mut Graph,
    message: &str,
    timestamp: Option<i64>,
) -> Result<Snapshot, ApiError> {
    Ok(match timestamp {
        Some(t) => g.commit_at(message, t)?,
        None => g.commit(message),
    })
}

fn version(a: &Args, key: &str) -> Result<VersionId, ApiError> {
    Ok(a.str(key)?.parse::<VersionId>()?)
}

pub(crate) fn policy(a: &Args) -> Result<UpdatePolicy, ApiError> {
    policy_or(a, "conservative")
}

/// `policy`, or `default` if it is left out.
pub(crate) fn policy_or(a: &Args, default: &str) -> Result<UpdatePolicy, ApiError> {
    match a.str_or("policy", default)? {
        "conservative" => Ok(UpdatePolicy::Conservative),
        "dynamic" => Ok(UpdatePolicy::Dynamic),
        other => Err(ApiError::request(format!(
            "{} must be \"conservative\" or \"dynamic\", not {other:?}",
            a.field("policy")
        ))),
    }
}

pub(crate) fn query_options(a: &Args<'_>) -> Result<QueryOptions, ApiError> {
    Ok(QueryOptions {
        max_rows: a.opt_u64("max_rows")?,
    })
}

/// `{steps, maintained, reason, rebuilds, text}` of a plan.
fn plan_json(plan: &QueryPlan) -> Json {
    json::obj([
        ("steps", steps_json(&plan.steps)),
        ("maintained", Json::Bool(plan.maintained)),
        ("reason", plan.reason.clone().map_or(Json::Null, Json::Str)),
        (
            "rebuilds",
            Json::Arr(plan.rebuilds.iter().cloned().map(Json::Str).collect()),
        ),
        ("text", Json::Str(plan.to_string())),
    ])
}

pub(crate) fn steps_json(steps: &[PlanStep]) -> Json {
    let text = |s: &str| Json::Str(s.into());
    let count = |n: Option<u64>| n.map_or(Json::Null, |n| uint(n.into()));
    let step = |step: &PlanStep| {
        json::obj([
            ("kind", text(step.kind)),
            ("part", text(&step.part)),
            (
                "binds",
                Json::Arr(step.binds.iter().map(|s| text(s)).collect()),
            ),
            ("access", step.access.map_or(Json::Null, text)),
            ("lookup", text(&step.lookup)),
            ("estimate", count(step.estimate)),
            ("rows", count(step.rows)),
            ("tried", count(step.tried)),
            ("steps", steps_json(&step.steps)),
        ])
    };
    Json::Arr(steps.iter().map(step).collect())
}

/// A query syntax error with the position as a UTF-16 offset (JavaScript string index).
pub(crate) fn query_error(text: &str, e: Error) -> ApiError {
    match e {
        Error::QuerySyntax { message, position } => {
            let offset = text
                .get(..position)
                .map_or(position, |head| head.encode_utf16().count());
            let mut err = ApiError::from(Error::QuerySyntax {
                message: message.clone(),
                position,
            });
            err.message = format!("query syntax error at offset {offset}: {message}");
            err.details = vec![("position", uint(offset as u128))];
            err
        }
        other => other.into(),
    }
}

fn index_summary(handle: u64, index: &Index) -> Json {
    let mode = |m: chronograph_core::UpdateMode| Json::Str(m.as_str().to_string());
    let opt_reason = |r: &Option<String>| opt_str_json(r.clone());
    let n = |x: u64| uint(u128::from(x));
    match index {
        Index::Paths(p) => {
            let st = p.stats();
            obj([
                ("index", n(handle)),
                ("kind", Json::Str("shortest_paths".into())),
                ("version", Json::Str(p.version_id().to_string())),
                ("source", Json::Str(p.source().to_string())),
                ("mode", mode(p.mode())),
                ("reachable", uint(p.reachable_count() as u128)),
                (
                    "stats",
                    obj([
                        ("reason", opt_reason(&st.reason)),
                        ("version_steps", n(st.version_steps)),
                        ("changed_edges", n(st.changed_edges)),
                        ("scanned_edges", n(st.scanned_edges)),
                        ("successful_relaxations", n(st.successful_relaxations)),
                        ("changed_labels", n(st.changed_labels)),
                        ("heap_pushes", n(st.heap_pushes)),
                        ("heap_pops", n(st.heap_pops)),
                        ("copied_blocks", n(st.copied_blocks)),
                        ("invalidated_labels", n(st.invalidated_labels)),
                    ]),
                ),
            ])
        }
        Index::Components(c) => {
            let st = c.stats();
            obj([
                ("index", n(handle)),
                ("kind", Json::Str("components".into())),
                ("version", Json::Str(c.version_id().to_string())),
                ("mode", mode(c.mode())),
                ("count", uint(c.component_count() as u128)),
                (
                    "stats",
                    obj([
                        ("reason", opt_reason(&st.reason)),
                        ("version_steps", n(st.version_steps)),
                        ("changed_edges", n(st.changed_edges)),
                        ("scanned_edges", n(st.scanned_edges)),
                        ("verified_removals", n(st.verified_removals)),
                        ("unions", n(st.unions)),
                        ("copied_blocks", n(st.copied_blocks)),
                    ]),
                ),
            ])
        }
        Index::PageRank(p) => {
            let st = p.stats();
            obj([
                ("index", n(handle)),
                ("kind", Json::Str("pagerank".into())),
                ("version", Json::Str(p.snapshot().version_id().to_string())),
                ("mode", mode(p.mode())),
                ("error_bound", float(p.error_bound())),
                (
                    "stats",
                    obj([
                        ("reason", opt_reason(&st.reason)),
                        ("touched_nodes", uint(st.touched_nodes as u128)),
                        ("pushes", n(st.pushes)),
                        ("cleanup", Json::Bool(st.cleanup)),
                    ]),
                ),
            ])
        }
        Index::StrongComponents(c) => analytics::strong_components_summary(handle, c),
        Index::Triangles(t) => analytics::triangles_summary(handle, t),
        Index::CoreNumbers(c) => analytics::core_numbers_summary(handle, c),
        Index::MaxFlow(f) => analytics::max_flow_summary(handle, f),
        Index::SpanningForest(f) => analytics::spanning_forest_summary(handle, f),
        Index::Dominators(d) => analytics::dominators_summary(handle, d),
        Index::Datalog(d) => datalog::summary(handle, d),
        Index::Standing(q) => crate::standing::summary(handle, q),
        Index::StandingSparql(q) => crate::standing_sparql::summary(handle, q),
        Index::Shacl(v) => crate::shacl::summary(handle, v),
        Index::Reasoner(r) => ontology::summary(handle, r),
    }
}

/// The `columns`, `kinds` and `rows` entries of the result of the statement `text`.
fn table(
    text: &str,
    params: &BTreeMap<String, Value>,
    columns: Vec<String>,
    rows: &[Vec<Value>],
    write: WriteValue,
) -> Result<Vec<(String, Json)>, ApiError> {
    let kind = |kind| match kind {
        Some(ColumnKind::Node) => Json::Str("node".to_string()),
        Some(ColumnKind::Relationship) => Json::Str("relationship".to_string()),
        None => Json::Null,
    };
    let kinds = column_kinds(text, params)?.into_iter().map(kind).collect();
    let rows = rows
        .iter()
        .map(|row| Json::Arr(row.iter().map(write).collect()))
        .collect();
    Ok(vec![
        (
            "columns".to_string(),
            Json::Arr(columns.into_iter().map(Json::Str).collect()),
        ),
        ("kinds".to_string(), Json::Arr(kinds)),
        ("rows".to_string(), Json::Arr(rows)),
    ])
}

fn pairs<T>(items: Vec<(std::sync::Arc<str>, T)>, f: impl Fn(T) -> Json) -> Json {
    Json::Arr(
        items
            .into_iter()
            .map(|(id, x)| Json::Arr(vec![Json::Str(id.to_string()), f(x)]))
            .collect(),
    )
}

/// The changes between two indexes as `[node, value in the first, value in the second]`.
fn value_changes<T>(changes: Vec<ValueChange<T>>, value: impl Fn(T) -> Json) -> Json {
    let row = |(node, old, new)| Json::Arr(vec![name(&node), value(old), value(new)]);
    Json::Arr(changes.into_iter().map(row).collect())
}

fn name(id: &std::sync::Arc<str>) -> Json {
    Json::Str(id.to_string())
}

impl Session {
    /// An empty session.
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles one request (a JSON object with an `"op"` field) and returns the JSON response.
    /// Never panics on malformed input: every problem becomes an error response.
    pub fn handle(&mut self, request: &str) -> String {
        let response = match json::parse(request) {
            Ok(req) => self.dispatch(&req),
            Err(message) => Err(ApiError::request(message)),
        };
        let mut out = String::new();
        match response {
            Ok(value) => obj([("ok", value)]).write(&mut out),
            Err(e) => obj([("error", e.to_json())]).write(&mut out),
        }
        out
    }

    /// Number of live snapshot and index handles.
    pub fn live_handles(&self) -> (usize, usize) {
        (self.snapshots.len(), self.indexes.len())
    }

    /// Number of live handles of linear programs.
    pub fn live_programs(&self) -> usize {
        self.programs.len()
    }

    /// Answers one request. Operations edit branches of the snapshots they are given, which
    /// share the interned node IDs and the version numbers of the lineage; both are taken back
    /// when the request fails (an unknown field or a late invalid edit, for example), and when it
    /// leaves nothing (an algorithm that takes copies of a graph apart). So version IDs follow from
    /// the requests that made a handle, and a client can make its versions again elsewhere.
    fn dispatch(&mut self, req: &Json) -> Result<Json, ApiError> {
        self.savepoint.replace(Some(Savepoint::new()));
        let last = self.next;
        let answer = self.answer(req);
        // All that such a request made is dropped by now, and nobody else has a reference.
        let savepoint = self.savepoint.take();
        if let (true, Some(savepoint)) = (answer.is_err() || self.next == last, savepoint) {
            savepoint.rollback();
        }
        answer
    }

    fn answer(&mut self, req: &Json) -> Result<Json, ApiError> {
        let a = Args::new(req, "request")?;
        let op = a.str("op")?;
        let out = self.run(op, &a)?;
        // Snapshot summaries include the content digest unless the request opts out with
        // `"digest": false` (the field exists only for operations that return snapshots).
        let with_digest = match out {
            Out::Snapshot(_)
            | Out::SameContent(..)
            | Out::MaybeSnapshot(_)
            | Out::Executed(..)
            | Out::Advanced(_) => a.bool_or("digest", true)?,
            _ => true,
        };
        a.finish()?;
        Ok(self.register(out, with_digest))
    }

    fn register(&mut self, out: Out, with_digest: bool) -> Json {
        let compute = |s: &Snapshot| if with_digest { digest(s) } else { Json::Null };
        match out {
            Out::Value(v) => v,
            Out::Snapshot(s) => {
                let d = compute(&s);
                self.add_snapshot(s, d)
            }
            Out::SameContent(s, like) => {
                let d = compute(&like);
                self.add_snapshot(s, d)
            }
            Out::MaybeSnapshot(s) => s.map_or(Json::Null, |s| {
                let d = compute(&s);
                self.add_snapshot(s, d)
            }),
            Out::Executed(s, parent, result) => {
                let d = compute(parent.as_ref().unwrap_or(&s));
                let mut summary = self.add_snapshot(s, d);
                if let Json::Obj(entries) = &mut summary {
                    entries.extend(result);
                }
                summary
            }
            Out::Advanced(stream) => {
                let d = compute(&stream.head);
                let mut summary = self.add_snapshot(stream.head, d);
                let indexes = stream
                    .indexes
                    .into_iter()
                    .map(|(index, extra)| self.add_index(index, extra))
                    .collect();
                if let Json::Obj(entries) = &mut summary {
                    entries.push(("versions".into(), uint(stream.versions as u128)));
                    entries.push(("indexes".into(), Json::Arr(indexes)));
                }
                summary
            }
            Out::Index(index) => self.add_index(index, Vec::new()),
            Out::Program(handle, lp) => {
                let handle = handle.unwrap_or_else(|| {
                    self.next += 1;
                    self.next
                });
                let summary = exact::program_json(handle, &lp);
                self.programs.insert(handle, lp);
                summary
            }
            Out::Release(snapshots, indexes, programs) => {
                let mut released = 0u64;
                for h in snapshots {
                    released += u64::from(self.snapshots.remove(&h).is_some());
                }
                for h in indexes {
                    released += u64::from(self.indexes.remove(&h).is_some());
                }
                for h in programs {
                    released += u64::from(self.programs.remove(&h).is_some());
                }
                obj([("released", uint(u128::from(released)))])
            }
        }
    }

    fn add_snapshot(&mut self, s: Snapshot, digest: Json) -> Json {
        self.next += 1;
        let summary = summary(self.next, &s, digest);
        self.snapshots.insert(self.next, s);
        summary
    }

    fn add_index(&mut self, index: Index, extra: Vec<(String, Json)>) -> Json {
        self.next += 1;
        let mut summary = index_summary(self.next, &index);
        if let Json::Obj(entries) = &mut summary {
            entries.extend(extra);
        }
        self.indexes.insert(self.next, index);
        summary
    }

    /// Has the savepoint of the request cover the lineage of `s`.
    fn cover(&self, s: &Snapshot) {
        if let Some(savepoint) = &mut *self.savepoint.borrow_mut() {
            savepoint.cover(s);
        }
    }

    fn snapshot(&self, a: &Args, key: &str) -> Result<Snapshot, ApiError> {
        let h = a.u64(key).map_err(|_| handle_error(a.field(key), None))?;
        let s = self
            .snapshots
            .get(&h)
            .ok_or_else(|| handle_error(a.field(key), Some(h)))?;
        self.cover(s);
        Ok(s.clone())
    }

    fn index(&self, a: &Args, key: &str) -> Result<&Index, ApiError> {
        let h = a.u64(key).map_err(|_| handle_error(a.field(key), None))?;
        let index = self
            .indexes
            .get(&h)
            .ok_or_else(|| handle_error(a.field(key), Some(h)))?;
        self.cover(index.snapshot());
        Ok(index)
    }

    fn program(&self, a: &Args) -> Result<(u64, &LinearProgram), ApiError> {
        let field = || a.field("program");
        let h = a.u64("program").map_err(|_| handle_error(field(), None))?;
        let lp = self.programs.get(&h);
        Ok((h, lp.ok_or_else(|| handle_error(field(), Some(h)))?))
    }

    /// The reasoner in the index that the field `key` names.
    fn reasoner(&self, a: &Args, key: &str) -> Result<Reasoner, ApiError> {
        match self.index(a, key)? {
            Index::Reasoner(r) => Ok(r.clone()),
            _ => Err(ApiError::request(format!(
                "{}: not a reasoner index",
                a.field(key)
            ))),
        }
    }

    /// The two indexes, `index` and `other`, that the operation `op` compares; `pick` takes those
    /// of the kind `kind`.
    fn compared<'s, T>(
        &'s self,
        a: &Args,
        op: &str,
        kind: &str,
        pick: impl Fn(&'s Index) -> Option<&'s T>,
    ) -> Result<(&'s T, &'s T), ApiError> {
        let one = |key: &str| {
            pick(self.index(a, key)?).ok_or_else(|| {
                ApiError::request(format!("{}: {op} needs a {kind} index", a.field(key)))
            })
        };
        Ok((one("index")?, one("other")?))
    }

    /// A list of handles, each a handle number (plain or `$int`), live in `live`, listed once;
    /// `release` and `advance` take them. Checked completely before anything happens, so a
    /// request either finds every listed handle or fails with a `HandleError` naming the first
    /// bad entry.
    fn handles(a: &Args, key: &str, live: impl Fn(u64) -> bool) -> Result<Vec<u64>, ApiError> {
        let Some(j) = a.opt(key) else {
            return Ok(Vec::new());
        };
        let Json::Arr(items) = j else {
            return Err(handle_error(a.field(key), None));
        };
        let mut seen = std::collections::BTreeSet::new();
        items
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let field = format!("{}[{i}]", a.field(key));
                let h = read_int(x, &field)
                    .ok()
                    .and_then(|h| u64::try_from(h).ok())
                    .ok_or_else(|| handle_error(field.clone(), None))?;
                if !live(h) {
                    return Err(handle_error(field, Some(h)));
                }
                if !seen.insert(h) {
                    let mut e = handle_error(field.clone(), Some(h));
                    e.message = format!("{field}: {h} is listed twice");
                    return Err(e);
                }
                Ok(h)
            })
            .collect()
    }

    fn run(&self, op: &str, a: &Args) -> Result<Out, ApiError> {
        Ok(match op {
            "version" => Out::Value(obj([
                ("version", Json::Str(VERSION.into())),
                ("snapshot_format", uint(u128::from(SNAPSHOT_FORMAT_VERSION))),
                (
                    "algorithms",
                    Json::Arr(
                        library::NAMES
                            .iter()
                            .map(|n| Json::Str((*n).into()))
                            .collect(),
                    ),
                ),
                (
                    "generators",
                    Json::Arr(
                        library::GENERATORS
                            .iter()
                            .map(|n| Json::Str((*n).into()))
                            .collect(),
                    ),
                ),
            ])),
            "generate" => {
                let name = a.str("generator")?;
                let empty = Json::Obj(Vec::new());
                let args = Args::new(a.opt("args").unwrap_or(&empty), "request.args")?;
                let s = library::generate(name, &args)?;
                args.finish()?;
                Out::Snapshot(s)
            }
            "handles" => {
                let (snapshots, indexes) = self.live_handles();
                let mut live = vec![
                    ("snapshots".to_string(), uint(snapshots as u128)),
                    ("indexes".to_string(), uint(indexes as u128)),
                ];
                if !self.programs.is_empty() {
                    live.push(("programs".into(), uint(self.live_programs() as u128)));
                }
                Out::Value(Json::Obj(live))
            }
            "release" => Out::Release(
                Self::handles(a, "snapshots", |h| self.snapshots.contains_key(&h))?,
                Self::handles(a, "indexes", |h| self.indexes.contains_key(&h))?,
                Self::handles(a, "programs", |h| self.programs.contains_key(&h))?,
            ),
            "create" => {
                let directed = a.bool_or("directed", true)?;
                let mut g = if a.bool_or("multigraph", false)? {
                    Graph::new_multi(directed)
                } else {
                    Graph::new(directed)
                };
                edit(&mut g, a, None)?;
                let (message, t) = (a.str_or("message", "")?, a.opt_i64("timestamp")?);
                Out::Snapshot(commit(&mut g, message, t)?)
            }
            "commit" => {
                let parent = self.snapshot(a, "parent")?;
                let mut g = parent.branch();
                edit(&mut g, a, None)?;
                let (message, t) = (a.str_or("message", "")?, a.opt_i64("timestamp")?);
                let child = commit(&mut g, message, t)?;
                match a.opt("edits") {
                    None => Out::SameContent(child, parent),
                    Some(Json::Arr(items)) if items.is_empty() => Out::SameContent(child, parent),
                    Some(_) => Out::Snapshot(child),
                }
            }
            "advance" => {
                let parent = self.snapshot(a, "parent")?;
                let indexes = Self::handles(a, "indexes", |h| self.indexes.contains_key(&h))?;
                let indexes: Vec<&Index> = indexes.iter().map(|h| &self.indexes[h]).collect();
                Out::Advanced(stream::advance(a, parent, &indexes)?)
            }
            "without_history" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::SameContent(s.without_history(), s)
            }
            "apply_diff" => {
                let mut g = self.snapshot(a, "snapshot")?.branch();
                g.apply_diff_with(&read_diff(a.req("diff")?)?, options(a)?)?;
                let (message, t) = (a.str_or("message", "")?, a.opt_i64("timestamp")?);
                Out::Snapshot(commit(&mut g, message, t)?)
            }
            "merge" => {
                let (ours, theirs) = (self.snapshot(a, "ours")?, self.snapshot(a, "theirs")?);
                let (message, t) = (a.str_or("message", "")?, a.opt_i64("timestamp")?);
                Out::Snapshot(merge_with(&ours, &theirs, message, t, options(a)?)?)
            }
            "rebase" => {
                let (s, onto) = (self.snapshot(a, "snapshot")?, self.snapshot(a, "onto")?);
                let options = options(a)?.with_times(times(a)?);
                Out::Snapshot(rebase_with(&s, &onto, options)?)
            }
            "amend" => {
                let s = self.snapshot(a, "snapshot")?;
                let (v, changes) = (version(a, "version")?, read_diff(a.req("diff")?)?);
                let message = a.str_or("message", "amend")?;
                Out::Snapshot(amend_with(&s, v, &changes, message, options(a)?)?)
            }
            "revert" => {
                let (s, v) = (self.snapshot(a, "snapshot")?, version(a, "version")?);
                let message = a.str_or("message", "revert")?;
                Out::Snapshot(revert_with(&s, v, message, options(a)?)?)
            }
            "ancestor" => {
                let (s, v) = (self.snapshot(a, "snapshot")?, version(a, "version")?);
                Out::Snapshot(s.ancestor(v)?)
            }
            "parent" => Out::MaybeSnapshot(self.snapshot(a, "snapshot")?.parent()),
            "as_of" => {
                let (s, t) = (self.snapshot(a, "snapshot")?, a.i64("timestamp")?);
                Out::MaybeSnapshot(s.as_of(t))
            }
            "info" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::Value(Json::Obj(info(&s, digest(&s))))
            }
            "content" => Out::Value(content(&self.snapshot(a, "snapshot")?, values(a)?)?),
            "history" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::Value(Json::Arr(
                    s.timeline()
                        .into_iter()
                        .map(|(v, t, m)| {
                            obj([
                                ("version", Json::Str(v.to_string())),
                                ("timestamp", opt_int(t)),
                                ("message", Json::Str(m.to_string())),
                            ])
                        })
                        .collect(),
                ))
            }
            "node_history" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::Value(changes_json(s.node_history(a.str("id")?), Json::Bool))
            }
            "edge_history" => {
                let s = self.snapshot(a, "snapshot")?;
                let weight = |x: Option<u64>| x.map_or(Json::Null, |x| uint(u128::from(x)));
                Out::Value(changes_json(
                    s.edge_history(a.str("u")?, a.str("v")?),
                    weight,
                ))
            }
            "node_attr_history" => {
                let (s, write) = (self.snapshot(a, "snapshot")?, values(a)?);
                let changes = s.node_attr_history(a.str("id")?, a.str("key")?);
                Out::Value(changes_json(changes, |x| {
                    x.map_or(Json::Null, |x| write(&x))
                }))
            }
            "edge_attr_history" => {
                let (s, write) = (self.snapshot(a, "snapshot")?, values(a)?);
                let changes = s.edge_attr_history(a.str("u")?, a.str("v")?, a.str("key")?);
                Out::Value(changes_json(changes, |x| {
                    x.map_or(Json::Null, |x| write(&x))
                }))
            }
            "parallel_edge_history" => {
                let (s, write) = (self.snapshot(a, "snapshot")?, values(a)?);
                let state = |(weight, attrs): (u64, std::sync::Arc<Attrs>)| {
                    obj([
                        ("weight", uint(u128::from(weight))),
                        ("attrs", map_json(&attrs, write)),
                    ])
                };
                let changes = s.parallel_edge_history(a.str("u")?, a.str("v")?, a.str("key")?)?;
                Out::Value(changes_json(changes, |x| x.map_or(Json::Null, state)))
            }
            "diff" => {
                let (old, new) = (self.snapshot(a, "old")?, self.snapshot(a, "new")?);
                Out::Value(diff_json(&diff(&old, &new)?))
            }
            "diff_by_content" => {
                let (old, new) = (self.snapshot(a, "old")?, self.snapshot(a, "new")?);
                Out::Value(diff_json(&diff_by_content(&old, &new)?))
            }
            "merge_changes" => {
                let (ours, theirs) = (self.snapshot(a, "ours")?, self.snapshot(a, "theirs")?);
                Out::Value(diff_json(&merge_changes_with(&ours, &theirs, options(a)?)?))
            }
            "merge_bases" => {
                let (x, y) = (self.snapshot(a, "a")?, self.snapshot(a, "b")?);
                let bases = merge_bases(&x, &y)?.into_iter();
                Out::Value(Json::Arr(bases.map(|v| Json::Str(v.to_string())).collect()))
            }
            "common_ancestor" => {
                let (x, y) = (self.snapshot(a, "a")?, self.snapshot(a, "b")?);
                Out::Value(Json::Str(common_ancestor(&x, &y)?.to_string()))
            }
            "is_ancestor" => {
                let (x, y) = (self.snapshot(a, "a")?, self.snapshot(a, "b")?);
                Out::Value(Json::Bool(x.is_ancestor_of(&y)))
            }
            "query" => {
                let (s, text) = (self.snapshot(a, "snapshot")?, a.str("query")?);
                let params = a
                    .opt("params")
                    .map(read_params)
                    .transpose()?
                    .unwrap_or_default();
                let write = values(a)?;
                let result = query_with(&s, text, &params, &query_options(a)?)
                    .map_err(|e| query_error(text, e))?;
                let table = table(text, &params, result.columns, &result.rows, write)?;
                Out::Value(Json::Obj(table))
            }
            "query_explain" => {
                let (s, text) = (self.snapshot(a, "snapshot")?, a.str("query")?);
                let params = a
                    .opt("params")
                    .map(read_params)
                    .transpose()?
                    .unwrap_or_default();
                let options = ExplainOptions {
                    run: a.bool_or("run", false)?,
                    max_rows: query_options(a)?.max_rows,
                };
                let plan =
                    explain_with(&s, text, &params, &options).map_err(|e| query_error(text, e))?;
                Out::Value(plan_json(&plan))
            }
            "query_history" => {
                let (s, write) = (self.snapshot(a, "snapshot")?, values(a)?);
                Out::Value(standing::history(&s, a, write)?)
            }
            "execute" => {
                let parent = self.snapshot(a, "parent")?;
                let mut g = parent.branch();
                edit(&mut g, a, None)?;
                let text = a.str("query")?;
                let params = a
                    .opt("params")
                    .map(read_params)
                    .transpose()?
                    .unwrap_or_default();
                let write = values(a)?;
                let result = execute_with(&mut g, text, &params, &query_options(a)?)
                    .map_err(|e| query_error(text, e))?;
                let (message, t) = (a.str_or("message", "")?, a.opt_i64("timestamp")?);
                let unchanged = !g.has_uncommitted_edits();
                let child = commit(&mut g, message, t)?;
                let c = &result.counters;
                let counters = [
                    ("nodes_created", c.nodes_created),
                    ("nodes_deleted", c.nodes_deleted),
                    ("edges_created", c.edges_created),
                    ("edges_deleted", c.edges_deleted),
                    ("properties_set", c.properties_set),
                    ("labels_added", c.labels_added),
                    ("labels_removed", c.labels_removed),
                ]
                .map(|(k, n)| (k, uint(u128::from(n))));
                let mut extra = table(text, &params, result.columns, &result.rows, write)?;
                extra.push(("counters".to_string(), obj(counters)));
                Out::Executed(child, unchanged.then_some(parent), extra)
            }
            "run" => {
                let s = self.snapshot(a, "snapshot")?;
                let name = a.str("algorithm")?;
                let empty = Json::Obj(Vec::new());
                let args = Args::new(a.opt("args").unwrap_or(&empty), "request.args")?;
                let resolve = |key: &str| self.snapshot(&args, key);
                let out = library::run(&s, name, &args, &resolve)?;
                args.finish()?;
                match out {
                    library::Output::Value(v) => Out::Value(v),
                    library::Output::Snapshot(s) => Out::Snapshot(s),
                }
            }
            "linear_program" => Out::Value(exact::solve_program(a, &exact::read_program(a)?)?),
            "lp_create" => Out::Program(None, exact::read_program(a)?),
            "lp_update" => {
                let (h, lp) = self.program(a)?;
                Out::Program(Some(h), exact::update_program(a, lp)?)
            }
            "lp_solve" => Out::Value(exact::solve_program(a, self.program(a)?.1)?),
            "to_bytes" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::Value(obj([("data", Json::Str(base64_encode(&s.to_bytes())))]))
            }
            "from_bytes" => Out::Snapshot(Snapshot::from_bytes(&base64_decode(a.str("data")?)?)?),
            "index" if a.str("kind")? == "shacl" => {
                let read = crate::shacl::Handles {
                    snapshot: &|a, k| self.snapshot(a, k),
                    reasoner: &|k| self.reasoner(a, k),
                };
                Out::Index(Index::Shacl(crate::shacl::build(a, &read)?))
            }
            "index" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::Index(match a.str("kind")? {
                    "shortest_paths" => {
                        let source = a.str("source")?;
                        let direction = match a.str_or("direction", "forward")? {
                            "forward" => Direction::Forward,
                            "reverse" => Direction::Reverse,
                            other => {
                                return Err(ApiError::request(format!(
                                    "request.direction must be \"forward\" or \"reverse\", not {other:?}"
                                )));
                            }
                        };
                        let options = SsspOptions::new()
                            .with_policy(policy(a)?)
                            .with_direction(direction);
                        Index::Paths(ShortestPaths::build_with(&s, source, options)?)
                    }
                    "components" => {
                        let options = ConnectivityOptions::new()
                            .with_policy(policy(a)?)
                            .with_weak(a.bool_or("weak", false)?);
                        Index::Components(Components::build_with(&s, options)?)
                    }
                    "pagerank" => Index::PageRank(PageRankIndex::build(
                        &s,
                        a.f64_or("damping", 0.85)?,
                        a.f64_or("tolerance", 1e-6)?,
                    )?),
                    "datalog" => Index::Datalog(datalog::build(&s, a)?),
                    "standing_query" => Index::Standing(crate::standing::build(&s, a)?),
                    "standing_sparql" => {
                        Index::StandingSparql(crate::standing_sparql::build(&s, a)?)
                    }
                    "reasoner" => Index::Reasoner(ontology::build(&s, a)?),
                    other => match analytics::build(other, &s, a)? {
                        Some(index) => index,
                        None => {
                            return Err(ApiError::request(format!(
                                "request.kind must be \"shortest_paths\", \"components\", \"pagerank\", \"strong_components\", \"triangles\", \"core_numbers\", \"max_flow\", \"spanning_forest\", \"dominators\", \"datalog\", \"standing_query\", \"standing_sparql\", \"shacl\" or \"reasoner\", not {other:?}"
                            )));
                        }
                    },
                })
            }
            "index_at" => Out::Index(match self.index(a, "index")? {
                Index::Shacl(v) if a.opt("reasoner").is_some() => {
                    Index::Shacl(v.at_reasoner(&self.reasoner(a, "reasoner")?)?)
                }
                index => index.at(&self.snapshot(a, "snapshot")?)?,
            }),
            "paths_changes" => {
                let (x, y) = self.compared(a, op, "shortest_paths", |i| match i {
                    Index::Paths(p) => Some(p),
                    _ => None,
                })?;
                Out::Value(value_changes(x.diff(y)?, |d| d.map_or(Json::Null, uint)))
            }
            "components_changes" => {
                let (x, y) = self.compared(a, op, "components", |i| match i {
                    Index::Components(c) => Some(c),
                    _ => None,
                })?;
                Out::Value(value_changes(x.diff(y)?, |id| name(&id)))
            }
            "datalog_changes" => {
                let (x, y) = self.compared(a, op, "datalog", |i| match i {
                    Index::Datalog(d) => Some(d),
                    _ => None,
                })?;
                Out::Value(datalog::changes(&x.changes(y)?))
            }
            "shacl_changes" => {
                let (x, y) = self.compared(a, op, "shacl", |i| match i {
                    Index::Shacl(v) => Some(v),
                    _ => None,
                })?;
                Out::Value(crate::shacl::changes(&x.changes(y)?))
            }
            "ontology_changes" => {
                let (x, y) = self.compared(a, op, "reasoner", |i| match i {
                    Index::Reasoner(r) => Some(r),
                    _ => None,
                })?;
                Out::Value(ontology::changes(&x.changes(y)?))
            }
            "datalog_timeline" | "shacl_timeline" | "ontology_timeline" => {
                let versions = || standing::snapshots(a, &|h| self.snapshots.get(&h).cloned());
                let feeds = match (op, self.index(a, "index")?) {
                    ("datalog_timeline", Index::Datalog(d)) => d
                        .timeline(&versions()?)?
                        .iter()
                        .map(datalog::changes)
                        .collect(),
                    ("shacl_timeline", Index::Shacl(v)) => v
                        .timeline(&versions()?)?
                        .iter()
                        .map(crate::shacl::changes)
                        .collect(),
                    ("ontology_timeline", Index::Reasoner(r)) => r
                        .timeline(&versions()?)?
                        .iter()
                        .map(ontology::changes)
                        .collect(),
                    _ => {
                        return Err(ApiError::request(format!(
                            "{}: wrong index kind for {op}",
                            a.field("index")
                        )));
                    }
                };
                Out::Value(Json::Arr(feeds))
            }
            "index_read" => Out::Value(match self.index(a, "index")? {
                Index::Paths(p) => match a.opt_str("node")? {
                    Some(node) => obj([
                        ("distance", p.distance_to(node)?.map_or(Json::Null, uint)),
                        (
                            "path",
                            p.path_to(node)?.map_or(Json::Null, |path| {
                                Json::Arr(path.iter().map(|n| Json::Str(n.to_string())).collect())
                            }),
                        ),
                    ]),
                    None => obj([
                        ("distances", pairs(p.distances(), uint)),
                        (
                            "tree",
                            pairs(p.tree(), |parent| Json::Str(parent.to_string())),
                        ),
                    ]),
                },
                Index::Components(c) => match a.opt_str("node")? {
                    Some(node) => obj([
                        ("component_size", uint(c.component_size(node)? as u128)),
                        ("representative", name(&c.representative(node)?)),
                    ]),
                    None => obj([
                        (
                            "components",
                            Json::Arr(
                                c.components()
                                    .iter()
                                    .map(|group| {
                                        Json::Arr(
                                            group
                                                .iter()
                                                .map(|n| Json::Str(n.to_string()))
                                                .collect(),
                                        )
                                    })
                                    .collect(),
                            ),
                        ),
                        ("count", uint(c.component_count() as u128)),
                    ]),
                },
                Index::PageRank(p) => obj([
                    ("scores", pairs(p.scores(), float)),
                    ("error_bound", float(p.error_bound())),
                ]),
                Index::StrongComponents(c) => analytics::read_strong_components(c, a)?,
                Index::Triangles(t) => analytics::read_triangles(t, a)?,
                Index::CoreNumbers(c) => analytics::read_core_numbers(c, a)?,
                Index::MaxFlow(f) => analytics::read_max_flow(f, a)?,
                Index::SpanningForest(f) => analytics::read_spanning_forest(f, a)?,
                Index::Dominators(d) => analytics::read_dominators(d, a)?,
                Index::Datalog(d) => datalog::read(d, a)?,
                Index::Standing(q) => crate::standing::read(q),
                Index::StandingSparql(q) => Json::Written(q.result().to_json()?),
                Index::Shacl(v) => crate::shacl::read(v, a)?,
                Index::Reasoner(r) => ontology::read(r, a)?,
            }),
            "index_explain" => Out::Value(match self.index(a, "index")? {
                Index::Datalog(d) => datalog::explain(d, a)?,
                Index::Reasoner(r) => ontology::explain(r, a)?,
                _ => {
                    return Err(ApiError::request(
                        "request.index: index_explain needs a datalog or reasoner index",
                    ));
                }
            }),
            "datalog" => Out::Value(datalog::evaluate(&self.snapshot(a, "snapshot")?, a)?),
            "datalog_explain" => Out::Value(datalog::plan(&self.snapshot(a, "snapshot")?, a)?),
            "datalog_history" => Out::Value(datalog::history(&self.snapshot(a, "snapshot")?, a)?),
            op if op.starts_with("standing_") => {
                let standing = |key: &str| match self.index(a, key)? {
                    q @ (Index::Standing(_) | Index::StandingSparql(_)) => Ok(q),
                    _ => Err(ApiError::request(format!(
                        "{}: {op} needs a standing query index",
                        a.field(key)
                    ))),
                };
                let resolve = |h: u64| self.snapshots.get(&h).cloned();
                Out::Value(crate::standing::run(op, a, &standing, &resolve)?)
            }
            "shacl_history" | "shacl_validate" => {
                let read = crate::shacl::Handles {
                    snapshot: &|a, k| self.snapshot(a, k),
                    reasoner: &|k| self.reasoner(a, k),
                };
                Out::Value(match op {
                    "shacl_history" => crate::shacl::history(a, &read)?,
                    _ => crate::shacl::validate(a, &read)?,
                })
            }
            "shacl_report" | "shacl_check" | "shacl_explain" => {
                let Index::Shacl(v) = self.index(a, "index")? else {
                    return Err(ApiError::request(format!(
                        "request.index: {op} needs a shacl index"
                    )));
                };
                match op {
                    "shacl_report" => Out::Snapshot(crate::shacl::report(v, a)?),
                    "shacl_check" => Out::Value(crate::shacl::check(v, a)?),
                    _ => Out::Value(crate::shacl::explain(v, a)?),
                }
            }
            op if op.starts_with("ontology_") => {
                let reasoner = |k: &str| self.reasoner(a, k);
                match ontology::run(op, a, &|k| self.snapshot(a, k), &reasoner)? {
                    ontology::Output::Value(v) => Out::Value(v),
                    ontology::Output::Snapshot(s) => Out::Snapshot(s),
                    ontology::Output::SnapshotWith(s, extra) => Out::Executed(s, None, extra),
                }
            }
            "sparql_query_history" => {
                let s = self.snapshot(a, "snapshot")?;
                Out::Value(crate::standing_sparql::history(&s, a)?)
            }
            "sparql_explain" => {
                let (s, text) = (self.snapshot(a, "snapshot")?, a.str("query")?);
                let options = crate::sparql::query_options(a)?;
                let run = a.bool_or("run", false)?;
                let plan = chronograph_core::sparql::explain(&s, text, &options, run)
                    .map_err(|e| query_error(text, e))?;
                Out::Value(plan_json(&plan))
            }
            "sparql_query" => {
                match crate::sparql::query(&self.snapshot(a, "snapshot")?, a, &query_error)? {
                    library::Output::Value(v) => Out::Value(v),
                    library::Output::Snapshot(s) => Out::Snapshot(s),
                }
            }
            "sparql_read_results" => Out::Value(crate::sparql::read_results(a)?),
            "sparql_update" => {
                let parent = self.snapshot(a, "parent")?;
                let u = crate::sparql::update(&parent, a, &query_error)?;
                Out::Executed(u.child, u.unchanged.then_some(parent), u.counts)
            }
            op if op.starts_with("rdf_") || op.starts_with("jsonld_") => {
                match crate::rdf::run(op, a, &|k| self.snapshot(a, k))? {
                    crate::rdf::Output::Fields(fields) => Out::Value(Json::Obj(fields)),
                    crate::rdf::Output::Snapshot(s, extra) => Out::Executed(s, None, extra),
                }
            }
            other => return Err(ApiError::request(format!("unknown op {other:?}"))),
        })
    }
}
