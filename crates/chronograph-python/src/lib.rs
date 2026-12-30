//! Python bindings for `chronograph-core` (`chronograph._native`).
//!
//! The extension only converts arguments and results; all graph semantics live in the core
//! crate. Pure-Rust work that can take noticeable time (traversals, shortest paths, index
//! updates, diffs, batch edits, serialization) runs with the interpreter detached, after every
//! native reference it needs has been cloned into owned values. Errors map to the exception
//! hierarchy defined in pure Python in `chronograph._errors`.

use std::fmt::Display;
use std::ops::RangeInclusive;
use std::sync::Arc;

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyInt, PyList, PyString, PyTuple};

mod algorithms;
mod arg;
mod arrow;
mod attrs;
mod cancel;
mod components;
mod cores;
mod csr;
mod datalog;
mod diff;
mod dominators;
mod ending;
mod flow;
mod incremental;
mod lp;
mod multi;
mod networkx;
mod ontology;
mod paths;
mod query;
mod rdf;
mod repo;
mod resolve;
mod shacl;
mod snapshot;
mod spanning;
mod sparql;
mod standing;
mod strong;
mod triangles;
mod workspace;

use attrs::{Slot, Target};
use cancel::{Compute, Objects, dict, list};
use diff::PyDiff;
use snapshot::PySnapshot;
use workspace::PyGraph;

/// Exception classes of `chronograph._errors`, imported on first use.
mod exc {
    pyo3::import_exception!(chronograph._errors, NotFoundError);
    pyo3::import_exception!(chronograph._errors, NodeNotFoundError);
    pyo3::import_exception!(chronograph._errors, EdgeNotFoundError);
    pyo3::import_exception!(chronograph._errors, AttributeNotFoundError);
    pyo3::import_exception!(chronograph._errors, InvalidValueError);
    pyo3::import_exception!(chronograph._errors, InvalidNodeIdError);
    pyo3::import_exception!(chronograph._errors, InvalidWeightError);
    pyo3::import_exception!(chronograph._errors, NodeExistsError);
    pyo3::import_exception!(chronograph._errors, EdgeExistsError);
    pyo3::import_exception!(chronograph._errors, DuplicateNodeError);
    pyo3::import_exception!(chronograph._errors, DuplicateEdgeError);
    pyo3::import_exception!(chronograph._errors, DuplicateAttributeError);
    pyo3::import_exception!(chronograph._errors, LineageError);
    pyo3::import_exception!(chronograph._errors, SourceMissingError);
    pyo3::import_exception!(chronograph._errors, SinkMissingError);
    pyo3::import_exception!(chronograph._errors, IndexMismatchError);
    pyo3::import_exception!(chronograph._errors, GraphKindError);
    pyo3::import_exception!(chronograph._errors, NotAcyclicError);
    pyo3::import_exception!(chronograph._errors, SnapshotFormatError);
    pyo3::import_exception!(chronograph._errors, MergeConflictError);
    pyo3::import_exception!(chronograph._errors, ChronographError);
    pyo3::import_exception!(chronograph._errors, LimitExceededError);
    pyo3::import_exception!(chronograph._errors, NotConnectedError);
    pyo3::import_exception!(chronograph._errors, ConvergenceError);
    pyo3::import_exception!(chronograph._errors, NegativeCycleError);
    pyo3::import_exception!(chronograph._errors, ReplayConflictError);
    pyo3::import_exception!(chronograph._errors, TimeOrderError);
    pyo3::import_exception!(chronograph._errors, RepositoryError);
    pyo3::import_exception!(chronograph._errors, RepositoryLockedError);
    pyo3::import_exception!(chronograph._errors, CommitNotFoundError);
    pyo3::import_exception!(chronograph._errors, RefNotFoundError);
    pyo3::import_exception!(chronograph._errors, RefConflictError);
    pyo3::import_exception!(chronograph._errors, NotFastForwardError);
    pyo3::import_exception!(chronograph._errors, PushRejectedError);
    pyo3::import_exception!(chronograph._errors, ParallelEdgeExistsError);
    pyo3::import_exception!(chronograph._errors, ParallelEdgeNotFoundError);
    pyo3::import_exception!(chronograph._errors, QuerySyntaxError);
    pyo3::import_exception!(chronograph._errors, RdfSyntaxError);
    pyo3::import_exception!(chronograph._errors, ComputationCancelledError);
    pyo3::import_exception!(chronograph._errors, ComputationTimeoutError);
}

fn to_py_err(e: core::Error) -> PyErr {
    use core::Error as E;
    let msg = e.to_string();
    let e = match e {
        E::AtVersion { source, .. } => *source,
        e => e,
    };
    match e {
        E::NodeNotFound(id) => exc::NodeNotFoundError::new_err((id,)),
        E::EdgeNotFound(u, v) => exc::EdgeNotFoundError::new_err(((u, v),)),
        E::EmptyNodeId => exc::InvalidNodeIdError::new_err((msg,)),
        E::NodeExists(n) => exc::NodeExistsError::new_err((msg, n)),
        E::EdgeExists(u, v) => exc::EdgeExistsError::new_err((msg, (u, v))),
        E::DuplicateNode(n) => exc::DuplicateNodeError::new_err((msg, n)),
        E::DuplicateEdge(u, v) => exc::DuplicateEdgeError::new_err((msg, (u, v))),
        E::UnrelatedLineage | E::NotDescendant { .. } | E::NotInHistory { .. } => {
            exc::LineageError::new_err((msg,))
        }
        E::SourceMissing(s) => exc::SourceMissingError::new_err((msg, s)),
        E::SinkMissing(s) => exc::SinkMissingError::new_err((msg, s)),
        E::SourceMismatch { .. } | E::DirectionMismatch | E::IndexMismatch(_) => {
            exc::IndexMismatchError::new_err((msg,))
        }
        E::ParallelEdgeExists { u, v, key } => {
            exc::ParallelEdgeExistsError::new_err((msg, (u, v), key))
        }
        E::ParallelEdgeNotFound { u, v, key } => {
            exc::ParallelEdgeNotFoundError::new_err(((u, v), key))
        }
        E::QuerySyntax { message, position } => exc::QuerySyntaxError::new_err((
            format!("query syntax error at byte {position}: {message}"),
            position,
        )),
        E::RdfSyntax {
            line,
            column,
            offset,
            ..
        } => exc::RdfSyntaxError::new_err((msg, line, column, offset)),
        E::RequiresUndirected
        | E::RequiresDirected
        | E::DirectednessMismatch
        | E::RequiresSimpleGraph
        | E::RequiresMultigraph => exc::GraphKindError::new_err((msg,)),
        E::NotAcyclic { cycle } => exc::NotAcyclicError::new_err((msg, cycle)),
        E::NegativeCycle(cycle) => exc::NegativeCycleError::new_err((msg, cycle)),
        E::InvalidFormat(_) => exc::SnapshotFormatError::new_err((msg,)),
        E::Overflow(_) | E::CapacityExceeded => exc::LimitExceededError::new_err((msg,)),
        E::NotConnected(_) => exc::NotConnectedError::new_err((msg,)),
        E::NoConvergence(n) => exc::ConvergenceError::new_err((msg, n)),
        E::IntegerProgramUnfinished(so_far) => {
            exc::ConvergenceError::new_err(lp::Unfinished(msg, so_far))
        }
        E::AttributeNotFound { target, key } => {
            exc::AttributeNotFoundError::new_err((msg, Target(target), key))
        }
        E::DuplicateAttribute { target, key } => {
            exc::DuplicateAttributeError::new_err((msg, Target(target), key))
        }
        E::MergeConflict(conflicts) => {
            let details: Vec<ConflictTuple> = conflicts.into_iter().map(conflict_tuple).collect();
            exc::MergeConflictError::new_err((msg, details))
        }
        E::ReplayConflict { version, conflicts } => {
            let details: Vec<ConflictTuple> = conflicts.into_iter().map(conflict_tuple).collect();
            exc::ReplayConflictError::new_err((msg, details, version))
        }
        E::TimeOrder {
            version,
            timestamp,
            parent,
        } => exc::TimeOrderError::new_err((msg, version, timestamp, parent)),
        E::Io {
            raw_os_error: Some(code),
            ..
        } => {
            // On Windows OSError translates the fourth argument (winerror) to errno.
            #[cfg(windows)]
            let args = (0, msg, None::<String>, code);
            #[cfg(not(windows))]
            let args = (code, msg);
            exc::RepositoryError::new_err(args)
        }
        E::Io { .. } => exc::RepositoryError::new_err((msg,)),
        E::Locked(_) => exc::RepositoryLockedError::new_err((msg,)),
        E::CommitNotFound(id) => exc::CommitNotFoundError::new_err((msg, id)),
        E::RefNotFound(name) => exc::RefNotFoundError::new_err((msg, name)),
        E::RefConflict {
            name,
            expected,
            actual,
        } => exc::RefConflictError::new_err((msg, name, expected, actual)),
        E::NotFastForward { name, current, new } => {
            exc::NotFastForwardError::new_err((msg, name, current, new))
        }
        E::PushRejected { name, reason } => exc::PushRejectedError::new_err((msg, name, reason)),
        E::Cancelled { timed_out: true } => exc::ComputationTimeoutError::new_err((msg,)),
        E::Cancelled { timed_out: false } => exc::ComputationCancelledError::new_err((msg,)),
        other => match other.kind() {
            core::ErrorKind::NotFound => exc::NotFoundError::new_err((msg,)),
            core::ErrorKind::Overflow => exc::LimitExceededError::new_err((msg,)),
            core::ErrorKind::Io => exc::RepositoryError::new_err((msg,)),
            _ => exc::InvalidValueError::new_err((msg,)),
        },
    }
}

/// `(kind, edge, node, base, ours, theirs, edges, key, keys)`, decoded by
/// `MergeConflictError.conflicts`.
type ConflictTuple = (
    &'static str,
    Option<(String, String)>,
    Option<String>,
    Slot,
    Slot,
    Slot,
    Vec<(String, String)>,
    Option<String>,
    Vec<String>,
);

/// The `(edge, node)` fields of a conflict about a node (`v` is `None`) or an edge.
fn element(u: String, v: Option<String>) -> (Option<(String, String)>, Option<String>) {
    match v {
        Some(v) => (Some((u, v)), None),
        None => (None, Some(u)),
    }
}

fn conflict_tuple(c: core::Conflict) -> ConflictTuple {
    let none = || Slot::Weight(None);
    match c {
        core::Conflict::Edge {
            u,
            v,
            base,
            ours,
            theirs,
        } => (
            "edge",
            Some((u, v)),
            None,
            Slot::Weight(base),
            Slot::Weight(ours),
            Slot::Weight(theirs),
            Vec::new(),
            None,
            Vec::new(),
        ),
        core::Conflict::NodeInUse { node, edges } => (
            "node_in_use",
            None,
            Some(node),
            none(),
            none(),
            none(),
            edges,
            None,
            Vec::new(),
        ),
        core::Conflict::MissingEndpoint { u, v, node } => (
            "missing_endpoint",
            Some((u, v)),
            Some(node),
            none(),
            none(),
            none(),
            Vec::new(),
            None,
            Vec::new(),
        ),
        core::Conflict::Attribute {
            u,
            v,
            key,
            base,
            ours,
            theirs,
        } => {
            let (edge, node) = element(u, v);
            (
                "attribute",
                edge,
                node,
                Slot::Value(base),
                Slot::Value(ours),
                Slot::Value(theirs),
                Vec::new(),
                Some(key),
                Vec::new(),
            )
        }
        core::Conflict::MissingAttributeTarget { u, v, key } => {
            let (edge, node) = element(u, v);
            (
                "missing_attribute_target",
                edge,
                node,
                none(),
                none(),
                none(),
                Vec::new(),
                Some(key),
                Vec::new(),
            )
        }
        core::Conflict::AttributesInUse { u, v, keys } => {
            let (edge, node) = element(u, v);
            (
                "attributes_in_use",
                edge,
                node,
                none(),
                none(),
                none(),
                Vec::new(),
                None,
                keys,
            )
        }
        other => (
            "other",
            None,
            Some(other.to_string()),
            none(),
            none(),
            none(),
            Vec::new(),
            None,
            Vec::new(),
        ),
    }
}

trait IntoPyResult<T> {
    fn py(self) -> PyResult<T>;
}

impl<T> IntoPyResult<T> for core::Result<T> {
    fn py(self) -> PyResult<T> {
        self.map_err(to_py_err)
    }
}

/// What `Compute::compute` returns for a computation that can fail for reasons of its own.
impl<T> IntoPyResult<T> for PyResult<core::Result<T>> {
    fn py(self) -> PyResult<T> {
        self?.map_err(to_py_err)
    }
}

/// Validated edge weight: `operator.index` in `0..=2**64-1`, excluding `bool`.
struct Weight(u64);

impl<'a, 'py> FromPyObject<'a, 'py> for Weight {
    type Error = PyErr;

    fn extract(obj: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        check_weight(&obj).map(Weight)
    }
}

fn type_name(obj: &Bound<'_, PyAny>) -> String {
    let name = obj.get_type().name();
    name.map_or_else(|_| "?".into(), |name| name.to_string_lossy().into_owned())
}

/// ``str(obj)``. Python lets the handlers of signals run there, even for a string, and `to_string` or a format would
/// swallow what they raise.
fn str_of(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(obj.str()?.to_string_lossy().into_owned())
}

/// ``repr(obj)`` (see [`str_of`]).
fn repr_of(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(obj.repr()?.to_string_lossy().into_owned())
}

/// What `__reduce__` raises for an object that nothing can make again from its pickle. Every such class
/// needs the method: without it, pickle protocols 0 and 1 write the name of the class and nothing else,
/// and only loading fails.
fn cannot_pickle<T>(obj: &Bound<'_, T>) -> PyErr {
    match obj.as_any().get_type().fully_qualified_name() {
        Ok(name) => {
            let name = name.to_string_lossy();
            PyTypeError::new_err(format!("cannot pickle '{name}' object"))
        }
        Err(e) => e,
    }
}

fn check_weight(obj: &Bound<'_, PyAny>) -> PyResult<u64> {
    let converted;
    let int = if let Ok(int) = obj.cast_exact::<PyInt>() {
        int
    } else {
        converted = arg::to_int(obj, &"weight", "an int")?;
        &converted
    };
    if let Ok(weight) = int.extract::<u64>() {
        return Ok(weight);
    }
    if !int.lt(0)? {
        return Err(exc::LimitExceededError::new_err((
            "weight must be at most 2**64 - 1",
        )));
    }
    // The value itself only while it is small: formatting a huge int can fail (Python limits
    // int-to-str conversions) and would not help.
    let got = int
        .extract::<i64>()
        .map_or_else(|_| "an int below -2**63".to_owned(), |w| w.to_string());
    Err(exc::InvalidWeightError::new_err((format!(
        "weight must be nonnegative, got {got}"
    ),)))
}

fn check_id(obj: &Bound<'_, PyAny>, what: impl Display) -> PyResult<String> {
    match obj.cast::<PyString>() {
        Ok(s) => Ok(s.to_str()?.to_owned()),
        Err(_) => Err(PyTypeError::new_err(format!(
            "{what} must be a str, not {}",
            type_name(obj)
        ))),
    }
}

/// Checks that a batch item is a tuple or list of exactly `n` elements.
fn check_arity(item: &Bound<'_, PyAny>, n: usize, expected: &str) -> PyResult<()> {
    check_arities(item, n..=n, expected).map(drop)
}

/// Checks that a batch item is a tuple or list with an allowed number of elements and returns
/// that number.
fn check_arities(
    item: &Bound<'_, PyAny>,
    allowed: RangeInclusive<usize>,
    expected: &str,
) -> PyResult<usize> {
    let sequence = item.is_instance_of::<PyTuple>() || item.is_instance_of::<PyList>();
    if sequence && allowed.contains(&item.len()?) {
        return item.len();
    }
    let got = if sequence {
        format!("a {} of length {}", type_name(item), item.len()?)
    } else {
        type_name(item)
    };
    Err(PyTypeError::new_err(format!("{expected}, got {got}")))
}

fn extract_pair(item: &Bound<'_, PyAny>) -> PyResult<(String, String)> {
    check_arity(item, 2, "edges must be (u, v) pairs")?;
    Ok((
        check_id(&item.get_item(0)?, "u")?,
        check_id(&item.get_item(1)?, "v")?,
    ))
}

fn extract_triple(item: &Bound<'_, PyAny>) -> PyResult<(String, String, u64)> {
    check_arity(item, 3, "edges must be (u, v, weight) triples")?;
    Ok((
        check_id(&item.get_item(0)?, "u")?,
        check_id(&item.get_item(1)?, "v")?,
        check_weight(&item.get_item(2)?)?,
    ))
}

/// Python-style quoting for argument values in error messages.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn parse_policy(policy: &str) -> PyResult<core::UpdatePolicy> {
    match policy {
        "conservative" => Ok(core::UpdatePolicy::Conservative),
        "dynamic" => Ok(core::UpdatePolicy::Dynamic),
        other => Err(exc::InvalidValueError::new_err((format!(
            "policy must be 'conservative' or 'dynamic', not {}",
            quoted(other)
        ),))),
    }
}

fn parse_direction(direction: &str) -> PyResult<core::Direction> {
    match direction {
        "forward" => Ok(core::Direction::Forward),
        "reverse" => Ok(core::Direction::Reverse),
        other => Err(exc::InvalidValueError::new_err((format!(
            "direction must be 'forward' or 'reverse', not {}",
            quoted(other)
        ),))),
    }
}

fn names_to_list<'py>(py: Python<'py>, names: &[Arc<str>]) -> PyResult<Bound<'py, PyList>> {
    list(py, names.iter().map(|n| &**n))
}

fn groups_to_list<'py>(py: Python<'py>, groups: &[Vec<Arc<str>>]) -> PyResult<Bound<'py, PyList>> {
    let (out, objects) = (PyList::empty(py), Objects::default());
    for g in groups {
        objects.next(py)?;
        out.append(names_to_list(py, g)?)?;
    }
    Ok(out)
}

fn edges_to_list<'py>(
    py: Python<'py>,
    edges: &[(Arc<str>, Arc<str>, u64)],
) -> PyResult<Bound<'py, PyList>> {
    list(py, edges.iter().map(|(u, v, w)| (&**u, &**v, *w)))
}

/// The changes between two indexes as ``{node: (old, new)}``, in ID order.
fn changes_to_dict<'py, T, V: IntoPyObject<'py>>(
    py: Python<'py>,
    changes: Vec<core::ValueChange<T>>,
    value: impl Fn(T) -> V,
) -> PyResult<Bound<'py, PyDict>> {
    let (d, objects) = (PyDict::new(py), Objects::default());
    for (node, old, new) in changes {
        objects.next(py)?;
        d.set_item(&*node, (value(old), value(new)))?;
    }
    Ok(d)
}

fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// Runs a query (see ``chronograph.query``) and returns ``(columns, rows)``. A syntax error
/// reports the character position in ``text``. ``max_rows`` bounds the rows of each step.
#[pyfunction]
#[pyo3(signature = (snapshot, text, params = None, max_rows = None))]
fn _query<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    params: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::max_rows)] max_rows: Option<u64>,
) -> PyResult<(Vec<String>, Bound<'py, PyList>)> {
    let values = query::params(params)?;
    let options = core::QueryOptions { max_rows };
    let (snap, owned) = (snapshot.inner.clone(), text.to_owned());
    let result = py
        .compute(move || core::query_with(&snap, &owned, &values, &options))?
        .map_err(|e| query::error(text, e))?;
    let objects = Objects::default();
    let rows = query::rows(py, &result.rows, &|| objects.next(py))?;
    Ok((result.columns, rows))
}
/// Breadth-first visit order from source (source first, neighbors in ID order).
#[pyfunction]
fn bfs<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let (snap, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let order = py.compute(move || core::bfs(&snap, &s)).py()?;
    names_to_list(py, &order)
}

/// Depth-first preorder from source (iterative; neighbors in ID order).
#[pyfunction]
fn dfs<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let (snap, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let order = py.compute(move || core::dfs(&snap, &s)).py()?;
    names_to_list(py, &order)
}

/// One shortest path as a list ([source] if equal), None if target is unreachable. Minimum
/// cost by default; with ``weighted=False`` every edge counts 1 (fewest hops).
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, *, weighted = true))]
fn shortest_path<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    weighted: bool,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let snap = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    let found = if weighted {
        py.compute(move || core::shortest_path(&snap, &s, &t))
            .py()?
    } else {
        py.compute(move || core::algorithms::shortest_path(&snap, &s, &t, false))
            .py()?
    };
    match found {
        Some(p) => Ok(Some(names_to_list(py, &p)?)),
        None => Ok(None),
    }
}

/// Strongly connected components (connected components if undirected), each sorted by ID and
/// ordered by their smallest ID.
#[pyfunction]
fn strongly_connected_components<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
) -> PyResult<Bound<'py, PyList>> {
    let snap = snapshot.inner.clone();
    let groups = py.compute(move || core::strongly_connected_components(&snap))?;
    groups_to_list(py, &groups)
}

/// The lexicographically smallest topological order of a directed acyclic graph.
/// NotAcyclicError (with ``.cycle``) if the graph has a directed cycle; GraphKindError for
/// undirected graphs.
#[pyfunction]
fn topological_sort<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
) -> PyResult<Bound<'py, PyList>> {
    let snap = snapshot.inner.clone();
    let order = py.compute(move || core::topological_sort(&snap)).py()?;
    names_to_list(py, &order)
}

/// Minimum spanning forest of an undirected graph as (u, v, weight) with u <= v, sorted by
/// (u, v). Ties are broken by (u, v) ID order, so the forest is unique. GraphKindError for
/// directed graphs.
#[pyfunction]
fn minimum_spanning_forest<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
) -> PyResult<Bound<'py, PyList>> {
    let snap = snapshot.inner.clone();
    let forest = py
        .compute(move || core::minimum_spanning_forest(&snap))
        .py()?;
    edges_to_list(py, &forest)
}

/// Edges whose removal disconnects their component, as (u, v) with u <= v, sorted. Self-loops
/// are never bridges. GraphKindError for directed graphs.
#[pyfunction]
fn bridges<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<Bound<'py, PyList>> {
    let snap = snapshot.inner.clone();
    let found = py.compute(move || core::bridges(&snap)).py()?;
    list(py, found.iter().map(|(u, v)| (&**u, &**v)))
}

/// Nodes whose removal disconnects their component (cut vertices), sorted. GraphKindError for
/// directed graphs.
#[pyfunction]
fn articulation_points<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
) -> PyResult<Bound<'py, PyList>> {
    let snap = snapshot.inner.clone();
    let found = py.compute(move || core::articulation_points(&snap)).py()?;
    names_to_list(py, &found)
}

/// Dominator tree from ``root`` as {node: immediate dominator} for every node reachable from
/// ``root`` except ``root`` itself: every path from ``root`` to a node passes through all of its
/// dominators. Arcs are followed in their direction (both ways if undirected).
#[pyfunction]
fn dominator_tree<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    root: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let (snap, r) = (snapshot.inner.clone(), check_id(root, "root")?);
    let tree = py.compute(move || core::dominator_tree(&snap, &r)).py()?;
    dict(py, tree.iter().map(|(n, idom)| (&**n, &**idom)))
}

/// The number of iterations of an analytic of LDBC Graphalytics. Unlike other numbers, one out of range
/// is an InvalidValueError.
fn max_iterations(obj: &Bound<'_, PyAny>) -> PyResult<u32> {
    arg::int(obj, &"max_iterations")?.ok_or_else(|| {
        exc::InvalidValueError::new_err(("max_iterations must lie in 0..=2**32 - 1",))
    })
}

/// PageRank (LDBC Graphalytics definition) as ((node, score) pairs sorted by node, iterations,
/// converged). Wrapped by chronograph.pagerank().
#[pyfunction]
#[pyo3(signature = (snapshot, damping, max_iterations, tolerance))]
fn _pagerank<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::damping)] damping: f64,
    #[pyo3(from_py_with = max_iterations)] max_iterations: u32,
    #[pyo3(from_py_with = arg::tolerance)] tolerance: f64,
) -> PyResult<(Bound<'py, PyList>, u32, bool)> {
    let snap = snapshot.inner.clone();
    let options = core::PageRankOptions::new()
        .with_damping(damping)
        .with_max_iterations(max_iterations)
        .with_tolerance(tolerance);
    let pr = py.compute(move || core::pagerank(&snap, options)).py()?;
    let scores = list(py, pr.scores().iter().map(|(n, s)| (&**n, *s)))?;
    Ok((scores, pr.iterations(), pr.converged()))
}

/// Label propagation (LDBC Graphalytics CDLP) as ((node, label) pairs sorted by node,
/// iterations, converged). Wrapped by chronograph.label_propagation().
#[pyfunction]
fn _label_propagation<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = max_iterations)] max_iterations: u32,
) -> PyResult<(Bound<'py, PyList>, u32, bool)> {
    let snap = snapshot.inner.clone();
    let lp = py.compute(move || core::label_propagation(&snap, max_iterations))?;
    let labels = list(py, lp.labels().iter().map(|(n, l)| (&**n, &**l)))?;
    Ok((labels, lp.iterations(), lp.converged()))
}

/// Chronograph native extension: versioned graphs, structural and distance diffs, and persistent
/// incremental indexes (shortest paths, connectivity, strong components, triangles, core
/// numbers, maximum flow, dominator trees). Import ``chronograph`` instead.
///
/// The module runs without the GIL on free-threaded CPython: snapshots, indexes and diffs are
/// immutable, the core types are `Send + Sync`, and calls on a `Graph` shared between threads
/// are serialized by an internal lock: a call waits (with the interpreter detached) until the
/// call in progress finishes, and each call is atomic; contention never raises. Only a Graph
/// whose earlier operation panicked refuses further calls, with RuntimeError.
#[pymodule(gil_used = false)]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", core::VERSION)?;
    m.add("SNAPSHOT_FORMAT_VERSION", core::SNAPSHOT_FORMAT_VERSION)?;
    m.add_class::<PyGraph>()?;
    m.add_class::<PySnapshot>()?;
    m.add_class::<paths::PyPaths>()?;
    m.add_class::<components::PyComponents>()?;
    m.add_class::<PyDiff>()?;
    m.add_class::<strong::PyStrongComponents>()?;
    m.add_class::<triangles::PyTriangles>()?;
    m.add_class::<cores::PyCoreNumbers>()?;
    m.add_class::<flow::PyMaxFlow>()?;
    m.add_class::<repo::PyRepository>()?;
    m.add_class::<repo::PyTransaction>()?;
    m.add_class::<repo::PyCommitInfo>()?;
    m.add_class::<repo::PyGcReport>()?;
    m.add_class::<repo::PyPackReport>()?;
    m.add_class::<repo::PyVerifyReport>()?;
    m.add_class::<repo::PyRepairReport>()?;
    m.add_class::<repo::PyRemoteRepository>()?;
    m.add_class::<repo::PyRepositoryServer>()?;
    m.add_class::<repo::PyPush>()?;
    m.add_class::<cancel::PyCancellationToken>()?;
    m.add_class::<cancel::PyCancellation>()?;
    m.add_function(wrap_pyfunction!(repo::_open_repository, m)?)?;
    m.add_function(wrap_pyfunction!(repo::_open_remote_repository, m)?)?;
    m.add_function(wrap_pyfunction!(workspace::_draft, m)?)?;
    m.add_function(wrap_pyfunction!(cancel::_watched, m)?)?;
    m.add_function(wrap_pyfunction!(cancel::_sequence_allowed, m)?)?;
    m.add_function(wrap_pyfunction!(_query, m)?)?;
    m.add_class::<incremental::PyPageRankIndex>()?;
    m.add_class::<incremental::PyLocalIndex>()?;
    m.add_function(wrap_pyfunction!(incremental::pagerank_index, m)?)?;
    m.add_function(wrap_pyfunction!(incremental::local_index, m)?)?;
    m.add_class::<spanning::PySpanningForest>()?;
    m.add_function(wrap_pyfunction!(spanning::spanning_forest, m)?)?;
    dominators::register(m)?;
    ending::register(m)?;
    datalog::register(m)?;
    query::register(m)?;
    standing::register(m)?;
    m.add_function(wrap_pyfunction!(diff::diff, m)?)?;
    m.add_function(wrap_pyfunction!(diff::common_ancestor, m)?)?;
    m.add_function(wrap_pyfunction!(diff::diff_since_common_ancestor, m)?)?;
    m.add_function(wrap_pyfunction!(diff::merge_bases, m)?)?;
    m.add_function(wrap_pyfunction!(diff::merge_changes, m)?)?;
    m.add_function(wrap_pyfunction!(diff::merge, m)?)?;
    m.add_function(wrap_pyfunction!(diff::rebase, m)?)?;
    m.add_function(wrap_pyfunction!(diff::amend, m)?)?;
    m.add_function(wrap_pyfunction!(diff::revert, m)?)?;
    m.add_function(wrap_pyfunction!(bfs, m)?)?;
    m.add_function(wrap_pyfunction!(dfs, m)?)?;
    m.add_function(wrap_pyfunction!(shortest_path, m)?)?;
    m.add_function(wrap_pyfunction!(paths::sssp, m)?)?;
    m.add_function(wrap_pyfunction!(components::connectivity, m)?)?;
    m.add_function(wrap_pyfunction!(strongly_connected_components, m)?)?;
    m.add_function(wrap_pyfunction!(topological_sort, m)?)?;
    m.add_function(wrap_pyfunction!(minimum_spanning_forest, m)?)?;
    m.add_function(wrap_pyfunction!(snapshot::_snapshot_from_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(attrs::_float_from_bits, m)?)?;
    m.add_function(wrap_pyfunction!(diff::diff_by_content, m)?)?;
    m.add_function(wrap_pyfunction!(bridges, m)?)?;
    m.add_function(wrap_pyfunction!(articulation_points, m)?)?;
    m.add_function(wrap_pyfunction!(dominator_tree, m)?)?;
    m.add_function(wrap_pyfunction!(_pagerank, m)?)?;
    m.add_function(wrap_pyfunction!(_label_propagation, m)?)?;
    m.add_function(wrap_pyfunction!(strong::strong_components, m)?)?;
    m.add_function(wrap_pyfunction!(triangles::triangles, m)?)?;
    m.add_function(wrap_pyfunction!(cores::core_numbers, m)?)?;
    m.add_function(wrap_pyfunction!(flow::max_flow, m)?)?;
    arrow::register(m)?;
    csr::register(m)?;
    algorithms::register(m)?;
    lp::register(m)?;
    networkx::register(m)?;
    rdf::register(m)?;
    shacl::register(m)?;
    ontology::register(m)?;
    sparql::register(m)?;
    Ok(())
}
