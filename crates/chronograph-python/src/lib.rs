//! Python bindings for `chronograph-core` (`chronograph._native`).
//!
//! The extension only converts arguments and results; all graph semantics live in the core
//! crate. Pure-Rust work that can take noticeable time (traversals, shortest paths, index
//! updates, diffs, batch edits, serialization) runs with the interpreter detached, after every
//! native reference it needs has been cloned into owned values. Errors map to the exception
//! hierarchy defined in pure Python in `chronograph._errors`.

use std::ops::{Deref, DerefMut, RangeInclusive};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};

use chronograph_core as core;
use pyo3::buffer::PyBuffer;
use pyo3::exceptions::{PyException, PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::MutexExt;
use pyo3::types::{
    PyBool, PyBytes, PyDict, PyInt, PyIterator, PyList, PyMemoryView, PyString, PyTuple,
};

mod algorithms;
mod arg;
mod arrow;
mod attrs;
mod cancel;
mod csr;
mod datalog;
mod dominators;
mod incremental;
mod lp;
mod multi;
mod ontology;
mod query;
mod rdf;
mod repo;
mod resolve;
mod shacl;
mod spanning;
mod sparql;
mod standing;

use arg::Items;
use attrs::{Slot, Target, attrs_to_dict, check_key, extract_attrs, option_to_py, to_value};
use cancel::{Compute, Objects, dict, list};
use resolve::Resolve;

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
    pyo3::import_exception!(chronograph._errors, LimitExceededError);
    pyo3::import_exception!(chronograph._errors, NotConnectedError);
    pyo3::import_exception!(chronograph._errors, ConvergenceError);
    pyo3::import_exception!(chronograph._errors, NegativeCycleError);
    pyo3::import_exception!(chronograph._errors, ReplayConflictError);
    pyo3::import_exception!(chronograph._errors, RepositoryError);
    pyo3::import_exception!(chronograph._errors, RepositoryLockedError);
    pyo3::import_exception!(chronograph._errors, CommitNotFoundError);
    pyo3::import_exception!(chronograph._errors, RefNotFoundError);
    pyo3::import_exception!(chronograph._errors, RefConflictError);
    pyo3::import_exception!(chronograph._errors, NotFastForwardError);
    pyo3::import_exception!(chronograph._errors, ParallelEdgeExistsError);
    pyo3::import_exception!(chronograph._errors, ParallelEdgeNotFoundError);
    pyo3::import_exception!(chronograph._errors, QuerySyntaxError);
    pyo3::import_exception!(chronograph._errors, ComputationCancelledError);
    pyo3::import_exception!(chronograph._errors, ComputationTimeoutError);
}

fn to_py_err(e: core::Error) -> PyErr {
    use core::Error as E;
    let msg = e.to_string();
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

/// One entry of `Snapshot.parallel_edge_history`.
type ParallelChange<'py> = (
    String,
    Option<(u64, Bound<'py, PyDict>)>,
    Option<(u64, Bound<'py, PyDict>)>,
);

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

/// Validated edge weight: an `int` (not `bool`) in `0..=2**64-1`. Validation happens on the
/// Python object before any numeric extraction.
struct Weight(u64);

impl<'a, 'py> FromPyObject<'a, 'py> for Weight {
    type Error = PyErr;

    fn extract(obj: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        check_weight(&obj).map(Weight)
    }
}

fn type_name(obj: &Bound<'_, PyAny>) -> String {
    obj.get_type()
        .name()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "?".into())
}

/// What `__reduce__` raises for an object that nothing can make again from its pickle. Every such class
/// needs the method: without it, pickle protocols 0 and 1 write the name of the class and nothing else,
/// and only loading fails.
fn cannot_pickle<T>(obj: &Bound<'_, T>) -> PyErr {
    match obj.as_any().get_type().fully_qualified_name() {
        Ok(name) => PyTypeError::new_err(format!("cannot pickle '{name}' object")),
        Err(e) => e,
    }
}

fn check_weight(obj: &Bound<'_, PyAny>) -> PyResult<u64> {
    if obj.is_instance_of::<PyBool>() || !obj.is_instance_of::<PyInt>() {
        return Err(PyTypeError::new_err(format!(
            "weight must be an int, not {}",
            type_name(obj)
        )));
    }
    let int = arg::index(obj)?;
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

fn check_id(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<String> {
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

/// Attribute history events as a list of ``(version_id, before, after)``.
fn history_to_list<'py>(
    py: Python<'py>,
    events: &[(core::VersionId, Option<core::Value>, Option<core::Value>)],
) -> PyResult<Bound<'py, PyList>> {
    let (out, objects) = (PyList::empty(py), Objects::default());
    for (id, before, after) in events {
        objects.next(py)?;
        out.append((
            id.to_string(),
            option_to_py(py, before)?,
            option_to_py(py, after)?,
        ))?;
    }
    Ok(out)
}

/// A mutable working branch. ``Graph(directed=True)`` starts a new lineage; ``Snapshot.branch()``
/// starts a workspace at an existing version. Edits are staged until ``commit()``. ``len(g)`` is
/// the number of nodes and ``id in g`` tests membership. Calls on one Graph from several threads
/// are serialized (each call is atomic); prefer one Graph per thread and share Snapshots.
#[pyclass(name = "Graph", module = "chronograph", frozen, weakref)]
struct PyGraph {
    /// Locked only for a moment, while the interpreter waits: never while Python code (iterators,
    /// conversions) runs, so a call cannot deadlock against itself or the interpreter. Calls that
    /// may need longer take the workspace out (see [`PyGraph::taken`]).
    inner: Mutex<Workspace>,
    /// Notified when a workspace is back.
    back: Condvar,
    /// Whether it belongs to an importer (see [`_draft`]).
    draft: bool,
}

enum Workspace {
    Here(Box<core::Graph>),
    /// A call on this thread has it.
    Taken(ThreadId),
    /// The call that had it panicked.
    Lost,
}

/// The workspace of a locked [`PyGraph`], which is there.
struct Locked<'a>(MutexGuard<'a, Workspace>);

impl Deref for Locked<'_> {
    type Target = core::Graph;

    fn deref(&self) -> &core::Graph {
        match &*self.0 {
            Workspace::Here(graph) => graph,
            _ => unreachable!("the workspace is there"),
        }
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut core::Graph {
        match &mut *self.0 {
            Workspace::Here(graph) => graph,
            _ => unreachable!("the workspace is there"),
        }
    }
}

impl PyGraph {
    fn wrap(graph: core::Graph) -> Self {
        PyGraph {
            inner: Mutex::new(Workspace::Here(Box::new(graph))),
            back: Condvar::new(),
            draft: false,
        }
    }

    /// Locks the workspace, detaching from the interpreter while waiting for another thread. That can
    /// be interrupted, like a computation. RuntimeError if a call further up on this thread has the
    /// workspace: then this is a signal handler (or a finalizer) that has interrupted it.
    fn lock(&self, py: Python<'_>) -> PyResult<Locked<'_>> {
        let unusable =
            || PyRuntimeError::new_err("this Graph is unusable: an earlier operation panicked");
        loop {
            let workspace = self.inner.lock_py_attached(py).map_err(|_| unusable())?;
            match &*workspace {
                Workspace::Here(_) => return Ok(Locked(workspace)),
                Workspace::Lost => return Err(unusable()),
                Workspace::Taken(by) if *by == thread::current().id() => {
                    return Err(PyRuntimeError::new_err(
                        "this Graph is in use by the call that has called this code (a function \
                         given to it) or that this code (a signal handler or finalizer) has \
                         interrupted",
                    ));
                }
                Workspace::Taken(_) => drop(workspace),
            }
            cancel::check(py)?;
            py.detach(|| {
                let workspace = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if matches!(&*workspace, Workspace::Taken(_)) {
                    drop(self.back.wait_timeout(workspace, cancel::PAUSE));
                }
            });
        }
    }

    /// Runs `f`, which may take long and can detach, on the workspace. Other threads that need it
    /// wait meanwhile.
    fn taken<T>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&mut core::Graph) -> PyResult<T>,
    ) -> PyResult<T> {
        /// Puts the workspace back, whatever happens.
        struct Back<'a, 'py>(&'a PyGraph, Python<'py>, Option<Box<core::Graph>>);
        impl Drop for Back<'_, '_> {
            fn drop(&mut self) {
                let workspace = match self.2.take() {
                    Some(graph) if !thread::panicking() => Workspace::Here(graph),
                    _ => Workspace::Lost,
                };
                // (Whoever has the lock may be waiting for the interpreter.)
                *(self.0.inner.lock_py_attached(self.1)).unwrap_or_else(PoisonError::into_inner) =
                    workspace;
                self.0.back.notify_all();
            }
        }
        let mut locked = self.lock(py)?;
        let taken = Workspace::Taken(thread::current().id());
        let Workspace::Here(graph) = std::mem::replace(&mut *locked.0, taken) else {
            unreachable!("the workspace is there")
        };
        drop(locked);
        let mut back = Back(self, py, Some(graph));
        f(back
            .2
            .as_mut()
            .expect("the workspace, until it is put back"))
    }

    /// For the loops that read the arguments of an edit: see [`PyGraph::edit`].
    fn objects(&self) -> Objects {
        if self.draft {
            Objects::default()
        } else {
            Objects::of_edit()
        }
    }

    /// Runs `f`, which edits the workspace, with the interpreter detached. It finishes once it has
    /// begun, unless the workspace is a draft.
    fn edit<T: Send>(&self, py: Python<'_>, f: impl FnOnce() -> T + Send) -> PyResult<T> {
        if self.draft {
            py.compute(f)
        } else {
            Ok(py.detach(f))
        }
    }

    /// Runs the edit `f` on the workspace (see [`PyGraph::edit`]).
    fn detached<T: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&mut core::Graph) -> core::Result<T> + Send,
    ) -> PyResult<T> {
        self.taken(py, |graph| self.edit(py, move || f(graph))?.py())
    }

    /// Applies the batch edit `op` to `items`, converted from Python by `convert_items` or a
    /// similar loop. When converting stopped at `failure` (a conversion error or an exception of
    /// the iterable), the first problem in input order is reported: an error of the items
    /// before it, if any, otherwise `failure`; nothing changes either way. The earlier items are
    /// checked by running `op` on them followed by `sentinel`, an item naming the empty ID, so
    /// that the atomic batch always fails (with `NodeNotFound("")` at the latest) and changes
    /// nothing. `names_empty` tells whether an item names the empty ID where `op` resolves
    /// nodes (such an item fails like the sentinel). Graph-kind errors, which do not belong to
    /// any item, do not take precedence over `failure`.
    fn batch<T: Send, R: Send>(
        &self,
        py: Python<'_>,
        (mut items, failure): (Vec<T>, Option<PyErr>),
        sentinel: T,
        names_empty: impl Fn(&T) -> bool,
        op: impl FnOnce(&mut core::Graph, Vec<T>) -> core::Result<R> + Send,
    ) -> PyResult<R> {
        let Some(failure) = failure else {
            return self.detached(py, move |g| op(g, items));
        };
        if items.is_empty() || interrupts(py, &failure) {
            return Err(failure);
        }
        let named_empty = items.iter().any(names_empty);
        items.push(sentinel);
        self.taken(py, |graph| {
            if graph.has_node("") {
                // Cannot happen (empty IDs are rejected everywhere), but then the sentinel could
                // succeed.
                return Err(failure);
            }
            match self.edit(py, move || op(graph, items))? {
                Err(core::Error::NodeNotFound(id)) if id.is_empty() && !named_empty => Err(failure),
                Err(core::Error::RequiresSimpleGraph | core::Error::RequiresMultigraph) | Ok(_) => {
                    Err(failure)
                }
                Err(e) => Err(to_py_err(e)),
            }
        })
    }
}

/// Whether an exception is no error of an item but wants to end what is going on
/// (`KeyboardInterrupt`, a cancellation), so that nothing else should be looked at before.
fn interrupts(py: Python<'_>, failure: &PyErr) -> bool {
    !failure.is_instance_of::<PyException>(py)
        || failure.is_instance_of::<exc::ComputationCancelledError>(py)
}

/// Converts the items of an iterable in input order until the first failure (of a conversion
/// or of the iterable itself): the converted items and that failure (see `PyGraph::batch`).
/// TypeError if `items` is not iterable.
fn convert_items<T>(
    items: &Bound<'_, PyAny>,
    objects: &Objects,
    mut convert: impl FnMut(&Bound<'_, PyAny>) -> PyResult<T>,
) -> PyResult<(Vec<T>, Option<PyErr>)> {
    let mut out = Vec::new();
    let mut iter = items.try_iter()?;
    while let Some(item) = objects.read(items.py(), &mut iter)? {
        match item.and_then(|item| convert(&item)) {
            Ok(x) => out.push(x),
            Err(e) => return Ok((out, Some(e))),
        }
    }
    Ok((out, None))
}

/// Node attribute items `(node, key, value)` from ``{node: {key: value}}``, in input order, until
/// the first conversion failure (see `PyGraph::batch`).
fn node_attr_items(
    values: &Bound<'_, PyAny>,
    objects: &Objects,
) -> PyResult<(Vec<NodeAttrItem>, Option<PyErr>)> {
    let mut out = Vec::new();
    let mut entries = attrs::elements(values)?;
    while let Some(entry) = objects.read(values.py(), &mut entries)? {
        let converted = entry.and_then(|(node, attrs)| {
            let node = check_id(&node, "node id")?;
            let mut items = Vec::new();
            let result = attrs::extract_attrs_into(&attrs, objects, &mut items);
            out.extend(items.into_iter().map(|(k, v)| (node.clone(), k, v)));
            result
        });
        if let Err(e) = converted {
            return Ok((out, Some(e)));
        }
    }
    Ok((out, None))
}

/// Edge attribute items `(u, v, key, value)` from ``{(u, v): {key: value}}`` (see
/// `node_attr_items`).
fn edge_attr_items(
    values: &Bound<'_, PyAny>,
    objects: &Objects,
) -> PyResult<(Vec<EdgeAttrItem>, Option<PyErr>)> {
    let mut out = Vec::new();
    let mut entries = attrs::elements(values)?;
    while let Some(entry) = objects.read(values.py(), &mut entries)? {
        let converted = entry.and_then(|(edge, attrs)| {
            let (u, v) = extract_pair(&edge)?;
            let mut items = Vec::new();
            let result = attrs::extract_attrs_into(&attrs, objects, &mut items);
            out.extend(items.into_iter().map(|(k, x)| (u.clone(), v.clone(), k, x)));
            result
        });
        if let Err(e) = converted {
            return Ok((out, Some(e)));
        }
    }
    Ok((out, None))
}

/// A node attribute item of a batch: `(node, key, value)`.
type NodeAttrItem = (String, String, core::Value);
/// An edge attribute item of a batch: `(u, v, key, value)`.
type EdgeAttrItem = (String, String, String, core::Value);

/// The sentinel of attribute batches (see `PyGraph::batch`).
fn node_attr_sentinel() -> NodeAttrItem {
    (String::new(), String::new(), core::Value::Int(0))
}

fn edge_attr_sentinel() -> EdgeAttrItem {
    (
        String::new(),
        String::new(),
        String::new(),
        core::Value::Int(0),
    )
}

fn workspace(directed: bool, multigraph: bool) -> core::Graph {
    if multigraph {
        core::Graph::new_multi(directed)
    } else {
        core::Graph::new(directed)
    }
}

/// A new workspace for an importer. Only the version that this commits may leave it: unlike the edits
/// of other workspaces, its batches can be stopped half way. None is made, and so nothing read, when a
/// block around the import is cancelled already.
#[pyfunction]
fn _draft(py: Python<'_>, directed: bool, multigraph: bool) -> PyResult<PyGraph> {
    cancel::check(py)?;
    Ok(PyGraph {
        draft: true,
        ..PyGraph::wrap(workspace(directed, multigraph).draft())
    })
}

#[pymethods]
impl PyGraph {
    #[new]
    #[pyo3(signature = (directed = true, multigraph = false))]
    fn new(directed: bool, multigraph: bool) -> Self {
        PyGraph::wrap(workspace(directed, multigraph))
    }

    /// Whether this lineage is a multigraph (`Graph(multigraph=True)`): any number of keyed
    /// parallel edges per pair of nodes, edited with `add_parallel_edge` and friends; reads and
    /// algorithms see one edge per connected pair with the smallest parallel weight.
    #[getter]
    fn multigraph(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self.lock(py)?.is_multigraph())
    }

    /// Adds a parallel edge from `u` to `v` (between them if undirected) to a multigraph and
    /// returns its key: `key`, or if None the number of parallel edges of the pair (increased
    /// until unused) as a string. GraphKindError for a simple graph, NodeNotFoundError,
    /// ParallelEdgeExistsError, and the attribute rules of `add_edge` (values nest at most 30
    /// levels); nothing changes on error. Every call copies the parallel edges that the pair
    /// already has: to add many, use `add_parallel_edges`.
    #[pyo3(
        signature = (u, v, weight = Weight(1), attrs = None, *, key = None),
        text_signature = "(self, u, v, weight=1, attrs=None, *, key=None)"
    )]
    fn add_parallel_edge(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        weight: Weight,
        attrs: Option<&Bound<'_, PyAny>>,
        key: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<String> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        let key = key.map(multi::key).transpose()?;
        let attrs = attrs.map(|attrs| extract_attrs(attrs, &self.objects()));
        let attrs = attrs.transpose()?.unwrap_or_default();
        let added = self
            .lock(py)?
            .add_parallel_edge(&u, &v, key.as_deref(), weight.0, attrs)
            .py()?;
        Ok(added.to_string())
    }

    /// Adds parallel edges from an iterable of `(u, v, key, weight)` or `(u, v, key, weight,
    /// attrs)` items, as `parallel_edges()` returns them, to a multigraph atomically, and returns
    /// their keys in input order. The result is that of `add_parallel_edge` for one after the
    /// other: a key of None picks the automatic key, attributes may be None. Any error, including
    /// one raised by the iterable itself, leaves the graph unchanged; the reported error is the
    /// first one in input order (ParallelEdgeExistsError also for a key that an earlier item
    /// took). Each pair of nodes is written once, however many parallel edges the batch adds.
    fn add_parallel_edges<'py>(
        &self,
        py: Python<'py>,
        edges: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let objects = self.objects();
        let converted = convert_items(edges, &objects, |item| multi::item(item, &objects))?;
        let sentinel = (String::new(), String::new(), None, 0, Vec::new());
        let empty = |(u, v, ..): &multi::Item| u.is_empty() || v.is_empty();
        let keys = self.batch(py, converted, sentinel, empty, |g, b| {
            g.add_parallel_edges(b)
        })?;
        // Nothing stops the call any more: the edges are there.
        PyList::new(py, keys.iter().map(|key| &**key))
    }

    /// Replaces the weight and/or the attributes of an existing parallel edge (None keeps the
    /// current value). ParallelEdgeNotFoundError if there is none with this key.
    #[pyo3(signature = (u, v, key, *, weight = None, attrs = None))]
    fn set_parallel_edge(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
        weight: Option<Weight>,
        attrs: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, multi::key(key)?);
        let attrs = attrs.map(|attrs| extract_attrs(attrs, &self.objects()));
        let attrs = attrs.transpose()?;
        let mut g = self.lock(py)?;
        let current = g
            .parallel_edges_between(&u, &v)
            .py()?
            .into_iter()
            .find(|e| *e.key == *key);
        let (weight, attrs): (u64, Vec<(String, core::Value)>) = match (current, weight, attrs) {
            (None, ..) => (0, Vec::new()),
            (Some(e), w, a) => (
                w.map_or(e.weight, |w| w.0),
                a.unwrap_or_else(|| {
                    e.attrs
                        .iter()
                        .map(|(k, x)| (k.to_string(), x.clone()))
                        .collect()
                }),
            ),
        };
        g.set_parallel_edge(&u, &v, &key, weight, attrs).py()
    }

    /// Removes a parallel edge (ParallelEdgeNotFoundError if there is none with this key); the
    /// edge of the pair disappears with its last parallel edge.
    fn remove_parallel_edge(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, multi::key(key)?);
        self.lock(py)?.remove_parallel_edge(&u, &v, &key).py()
    }

    /// The parallel edges between `u` and `v` in the working state, sorted by key, as
    /// `(u, v, key, weight)` (with `data=True` also the attributes).
    #[pyo3(signature = (u, v, *, data = false))]
    fn parallel_edges<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        data: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        let edges = self.lock(py)?.parallel_edges_between(&u, &v).py()?;
        multi::edge_list(py, &edges, data)
    }

    /// Whether edge orientation matters.
    #[getter]
    fn directed(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self.lock(py)?.is_directed())
    }

    /// Number of nodes in the working state.
    #[getter]
    fn node_count(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.lock(py)?.node_count())
    }

    /// Number of logical edges in the working state (a self-loop counts once).
    #[getter]
    fn edge_count(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.lock(py)?.edge_count())
    }

    /// Version this workspace was branched from or last committed (None before the first commit).
    #[getter]
    fn parent_id(&self, py: Python<'_>) -> PyResult<Option<String>> {
        Ok(self.lock(py)?.parent_id().map(|v| v.to_string()))
    }

    /// Whether any edit succeeded since the last commit.
    #[getter]
    fn uncommitted(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self.lock(py)?.has_uncommitted_edits())
    }

    /// Adds an isolated node, optionally with attributes (a mapping of str keys to values),
    /// atomically. NodeExistsError if present, InvalidNodeIdError for "", TypeError for non-str
    /// IDs or unsupported attribute values.
    #[pyo3(signature = (id, attrs = None))]
    fn add_node(
        &self,
        py: Python<'_>,
        id: &Bound<'_, PyAny>,
        attrs: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let id = check_id(id, "node id")?;
        match attrs {
            None => self.lock(py)?.add_node(&id).py(),
            Some(attrs) => {
                let attrs = extract_attrs(attrs, &self.objects())?;
                self.lock(py)?.add_node_with_attrs(&id, attrs).py()
            }
        }
    }

    /// Removes a node, all incident edges and their attributes. NodeNotFoundError if missing.
    fn remove_node(&self, py: Python<'_>, id: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = check_id(id, "node id")?;
        self.lock(py)?.remove_node(&id).py()
    }

    /// Adds an edge (default weight 1), optionally with attributes, atomically.
    /// NodeNotFoundError for missing endpoints, EdgeExistsError if it exists (either
    /// orientation if undirected).
    #[pyo3(
        signature = (u, v, weight = Weight(1), attrs = None),
        text_signature = "(self, u, v, weight=1, attrs=None)"
    )]
    fn add_edge(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        weight: Weight,
        attrs: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        match attrs {
            None => self.lock(py)?.add_edge(&u, &v, weight.0).py(),
            Some(attrs) => {
                let attrs = extract_attrs(attrs, &self.objects())?;
                self.lock(py)?
                    .add_edge_with_attrs(&u, &v, weight.0, attrs)
                    .py()
            }
        }
    }

    /// Removes an existing edge. NodeNotFoundError or EdgeNotFoundError if missing.
    fn remove_edge(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        self.lock(py)?.remove_edge(&u, &v).py()
    }

    /// Changes the weight of an existing edge. NodeNotFoundError or EdgeNotFoundError if missing.
    fn set_weight(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        weight: Weight,
    ) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        self.lock(py)?.set_weight(&u, &v, weight.0).py()
    }

    /// Adds every node from an iterable atomically. The iterable is consumed first, then the
    /// batch is validated (types, empty IDs, duplicates, existing nodes) and applied in one native
    /// call. Any error, including one raised by the iterable itself, leaves the graph unchanged;
    /// the reported error is the first one in input order.
    fn add_nodes(&self, py: Python<'_>, ids: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = |item: &Bound<'_, PyAny>| check_id(item, "node id");
        let (batch, failure) = convert_items(ids, &self.objects(), id)?;
        let Some(failure) = failure else {
            return self.detached(py, move |g| g.add_nodes(batch));
        };
        if interrupts(py, &failure) {
            return Err(failure);
        }
        // The IDs before the failure come first in input order.
        self.detached(py, move |g| {
            let mut seen = std::collections::HashSet::with_capacity(batch.len());
            for id in &batch {
                if id.is_empty() {
                    return Err(core::Error::EmptyNodeId);
                }
                if !seen.insert(id.as_str()) {
                    return Err(core::Error::DuplicateNode(id.clone()));
                }
                if g.has_node(id) {
                    return Err(core::Error::NodeExists(id.clone()));
                }
            }
            Ok(())
        })?;
        Err(failure)
    }

    /// Adds edges from an iterable of ``(u, v, weight)`` triples atomically (same rules as
    /// ``add_nodes``; for undirected graphs duplicates in either orientation are rejected).
    /// For very large imports pass bounded chunks, for example 1,000,000 edges per call.
    fn add_edges(&self, py: Python<'_>, edges: &Bound<'_, PyAny>) -> PyResult<()> {
        let converted = convert_items(edges, &self.objects(), extract_triple)?;
        let sentinel = (String::new(), String::new(), 0);
        let empty = |(u, v, _): &(String, String, u64)| u.is_empty() || v.is_empty();
        self.batch(py, converted, sentinel, empty, |g, b| g.add_edges(b))
    }

    /// Removes nodes (and all their incident edges) atomically: every ID must exist and appear
    /// once, otherwise nothing changes and the first error in input order is raised
    /// (NodeNotFoundError, DuplicateNodeError).
    fn remove_nodes(&self, py: Python<'_>, ids: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = |item: &Bound<'_, PyAny>| check_id(item, "node id");
        let converted = convert_items(ids, &self.objects(), id)?;
        let empty = |id: &String| id.is_empty();
        self.batch(py, converted, String::new(), empty, |g, b| {
            g.remove_nodes(b)
        })
    }

    /// Removes edges given as ``(u, v)`` pairs atomically: every edge must exist and appear once
    /// (in either orientation if undirected), otherwise nothing changes and the first error in
    /// input order is raised (NodeNotFoundError, EdgeNotFoundError, DuplicateEdgeError).
    fn remove_edges(&self, py: Python<'_>, edges: &Bound<'_, PyAny>) -> PyResult<()> {
        let converted = convert_items(edges, &self.objects(), extract_pair)?;
        let sentinel = (String::new(), String::new());
        let empty = |(u, v): &(String, String)| u.is_empty() || v.is_empty();
        self.batch(py, converted, sentinel, empty, |g, b| g.remove_edges(b))
    }

    /// Changes the weights of existing edges given as ``(u, v, weight)`` triples atomically
    /// (same rules as ``remove_edges``).
    fn set_weights(&self, py: Python<'_>, edges: &Bound<'_, PyAny>) -> PyResult<()> {
        let converted = convert_items(edges, &self.objects(), extract_triple)?;
        let sentinel = (String::new(), String::new(), 0);
        let empty = |(u, v, _): &(String, String, u64)| u.is_empty() || v.is_empty();
        self.batch(py, converted, sentinel, empty, |g, b| g.set_weights(b))
    }

    /// Applies a change set (a Diff, for example ``diff(a, b)``) with three-way semantics: per
    /// node, edge and attribute, a value that already equals the change's result is kept, a
    /// value equal to its starting point is changed, anything else is a conflict; the result must
    /// also be a valid graph. All or nothing: MergeConflictError (with ``.conflicts``) leaves the
    /// workspace unchanged. Applying the same change set twice is a no-op the second time.
    ///
    /// ``implied_nodes=True`` says that nodes are implied by their edges, as the terms of RDF are by
    /// their triples: always pass it for a graph that holds RDF. Then only edges and attributes are
    /// compared, and nodes follow from them. An edge that the change adds or keeps brings its ends,
    /// and an attribute that it sets brings its node. A node goes with the last edge or attribute
    /// that the change takes, whether the change removes it or not, and one that has any left stays.
    /// So no conflict is about a node. A node that stood alone before stays unless the change removes
    /// it, and one that the change adds is there afterwards. In RDF, each annotation of a triple comes
    /// and goes by itself as well, wherever a version keeps it.
    ///
    /// ``resolve`` settles conflicts as in ``merge``: ``"ours"`` keeps what the workspace has, and
    /// ``"theirs"`` makes the change. What comes back here has what the change set says about it, and
    /// no more: where that does not tell the weight of an edge, it stays a conflict. (``merge``,
    /// ``rebase`` and ``revert`` know the whole version.)
    #[pyo3(signature = (changes, *, implied_nodes = false, resolve = None))]
    fn apply_diff(
        &self,
        py: Python<'_>,
        changes: PyRef<'_, PyDiff>,
        implied_nodes: bool,
        resolve: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let (changes, resolve) = (changes.inner.clone(), Resolve::read(resolve)?);
        self.taken(py, |g| {
            resolve.run(py, implied_nodes, g.is_multigraph(), move |options| {
                g.apply_diff_with(&changes, options)
            })
        })
    }

    /// Whether the node exists in the working state.
    fn has_node(&self, py: Python<'_>, id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let id = check_id(id, "node id")?;
        Ok(self.lock(py)?.has_node(&id))
    }

    /// Whether the edge exists in the working state.
    fn has_edge(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        Ok(self.lock(py)?.has_edge(&u, &v))
    }

    /// Weight of an existing edge in the working state.
    fn weight(&self, py: Python<'_>, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<u64> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        self.lock(py)?.weight(&u, &v).py()
    }

    /// Sets attribute ``key`` of node ``id`` (adding or replacing it). Values are bool, int
    /// (64-bit), float, str, sequences (stored as lists) and mappings with str keys (stored as
    /// dicts), nested at most 32 levels; None is allowed only inside sequences and mappings (to
    /// unset an attribute, use ``del_node_attr``).
    fn set_node_attr(
        &self,
        py: Python<'_>,
        id: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (id, key) = (check_id(id, "node id")?, check_key(key)?);
        let value = to_value(value, 0, &self.objects())?;
        self.lock(py)?.set_node_attr(&id, &key, value).py()
    }

    /// Removes attribute ``key`` of node ``id``; AttributeNotFoundError if it is not set.
    fn del_node_attr(
        &self,
        py: Python<'_>,
        id: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (id, key) = (check_id(id, "node id")?, check_key(key)?);
        self.lock(py)?.remove_node_attr(&id, &key).py()
    }

    /// Sets several attributes of node ``id`` from a mapping, atomically.
    fn update_node_attrs(
        &self,
        py: Python<'_>,
        id: &Bound<'_, PyAny>,
        attrs: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let id = check_id(id, "node id")?;
        let mut items = Vec::new();
        let failure = attrs::extract_attrs_into(attrs, &self.objects(), &mut items).err();
        let batch: Vec<NodeAttrItem> = items.into_iter().map(|(k, v)| (id.clone(), k, v)).collect();
        let empty = |(n, _, _): &NodeAttrItem| n.is_empty();
        self.batch(py, (batch, failure), node_attr_sentinel(), empty, |g, b| {
            g.set_node_attrs(b)
        })
    }

    /// Sets attributes of many nodes from ``{node: {key: value}}``, atomically.
    fn set_node_attributes(&self, py: Python<'_>, values: &Bound<'_, PyAny>) -> PyResult<()> {
        let converted = node_attr_items(values, &self.objects())?;
        let empty = |(n, _, _): &NodeAttrItem| n.is_empty();
        self.batch(py, converted, node_attr_sentinel(), empty, |g, b| {
            g.set_node_attrs(b)
        })
    }

    /// Attributes of node ``id`` in the working state, as a new dict.
    fn node_attrs<'py>(
        &self,
        py: Python<'py>,
        id: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let id = check_id(id, "node id")?;
        let attrs = self.lock(py)?.node_attrs(&id).py()?;
        attrs_to_dict(py, &attrs)
    }

    /// Sets attribute ``key`` of edge (u, v) (either orientation if undirected); the value rules
    /// of ``set_node_attr`` apply.
    fn set_edge_attr(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, check_key(key)?);
        let value = to_value(value, 0, &self.objects())?;
        self.lock(py)?.set_edge_attr(&u, &v, &key, value).py()
    }

    /// Removes attribute ``key`` of edge (u, v); AttributeNotFoundError if it is not set.
    fn del_edge_attr(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, check_key(key)?);
        self.lock(py)?.remove_edge_attr(&u, &v, &key).py()
    }

    /// Sets several attributes of edge (u, v) from a mapping, atomically.
    fn update_edge_attrs(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        attrs: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        let mut items = Vec::new();
        let failure = attrs::extract_attrs_into(attrs, &self.objects(), &mut items).err();
        let batch: Vec<EdgeAttrItem> = items
            .into_iter()
            .map(|(k, x)| (u.clone(), v.clone(), k, x))
            .collect();
        let empty = |(u, v, _, _): &EdgeAttrItem| u.is_empty() || v.is_empty();
        self.batch(py, (batch, failure), edge_attr_sentinel(), empty, |g, b| {
            g.set_edge_attrs(b)
        })
    }

    /// Sets attributes of many edges from ``{(u, v): {key: value}}``, atomically.
    fn set_edge_attributes(&self, py: Python<'_>, values: &Bound<'_, PyAny>) -> PyResult<()> {
        let converted = edge_attr_items(values, &self.objects())?;
        let empty = |(u, v, _, _): &EdgeAttrItem| u.is_empty() || v.is_empty();
        self.batch(py, converted, edge_attr_sentinel(), empty, |g, b| {
            g.set_edge_attrs(b)
        })
    }

    /// Attributes of edge (u, v) in the working state, as a new dict.
    fn edge_attrs<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        let attrs = self.lock(py)?.edge_attrs(&u, &v).py()?;
        attrs_to_dict(py, &attrs)
    }

    /// Freezes the working state into a new immutable Snapshot (even if nothing changed).
    /// ``timestamp`` is an optional int in ``-2**63..=2**63 - 1`` on any scale (for example Unix
    /// milliseconds; Chronograph never reads a clock) that must not be earlier than the parent's
    /// time (InvalidValueError; LimitExceededError outside the range; nothing changes either
    /// way); see ``Snapshot.as_of``.
    #[pyo3(signature = (message = "", *, timestamp = None))]
    fn commit(
        &self,
        py: Python<'_>,
        message: &str,
        #[pyo3(from_py_with = arg::timestamp)] timestamp: Option<i64>,
    ) -> PyResult<PySnapshot> {
        let mut graph = self.lock(py)?;
        let inner = match timestamp {
            None => graph.commit(message),
            Some(t) => graph.commit_at(message, t).py()?,
        };
        Ok(PySnapshot { inner })
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.lock(py)?.node_count())
    }

    fn __contains__(&self, py: Python<'_>, id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(id) = id.cast::<PyString>() else {
            return Ok(false);
        };
        let id = id.to_str()?.to_owned();
        Ok(self.lock(py)?.has_node(&id))
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let g = self.lock(py)?;
        Ok(format!(
            "Graph(directed={}{}, nodes={}, edges={}, parent_id={}, uncommitted={})",
            py_bool(g.is_directed()),
            if g.is_multigraph() {
                ", multigraph=True"
            } else {
                ""
            },
            g.node_count(),
            g.edge_count(),
            g.parent_id()
                .map_or("None".to_string(), |v| format!("'{v}'")),
            py_bool(g.has_uncommitted_edits()),
        ))
    }
}

/// An immutable committed version. Only snapshots are algorithm inputs. A snapshot stays valid
/// after the workspace that produced it is gone. ``len(s)`` is the number of nodes, ``id in s``
/// tests membership and iterating yields node IDs in sorted order. Snapshots pickle through
/// ``to_bytes()``: the copy has the same content and message but starts a new lineage.
#[pyclass(name = "Snapshot", module = "chronograph", frozen, weakref)]
struct PySnapshot {
    inner: core::Snapshot,
}

#[pymethods]
impl PySnapshot {
    /// Opaque version ID, unique within the lineage (not stable across processes).
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// Parent version ID, None for the root.
    #[getter]
    fn parent_id(&self) -> Option<String> {
        self.inner.parent_id().map(|v| v.to_string())
    }

    /// The commit's timestamp (``Graph.commit(..., timestamp=...)``), None if it has none.
    #[getter]
    fn timestamp(&self) -> Option<i64> {
        self.inner.timestamp()
    }

    /// Whether this version belongs to a multigraph lineage (see `Graph.multigraph`).
    #[getter]
    fn multigraph(&self) -> bool {
        self.inner.is_multigraph()
    }

    /// Parallel edges of a multigraph as `(u, v, key, weight)` (with `data=True` also the
    /// attributes), sorted by `(u, v, key)`: every one, or with `u` and `v` those between
    /// the two nodes. GraphKindError for a simple graph.
    #[pyo3(signature = (u = None, v = None, *, data = false))]
    fn parallel_edges<'py>(
        &self,
        py: Python<'py>,
        u: Option<&Bound<'_, PyAny>>,
        v: Option<&Bound<'_, PyAny>>,
        data: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let edges = match (u, v) {
            (None, None) => py.compute(|| self.inner.parallel_edges()).py()?,
            (Some(u), Some(v)) => {
                let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
                let count = self
                    .inner
                    .edge_attrs(&u, &v)
                    .map_or(0, |records| records.len());
                py.look_up(count, || self.inner.parallel_edges_between(&u, &v))
                    .py()?
            }
            _ => {
                return Err(PyTypeError::new_err("pass both u and v, or neither"));
            }
        };
        multi::edge_list(py, &edges, data)
    }

    /// `(weight, attrs)` of one parallel edge (ParallelEdgeNotFoundError if none has this key).
    fn parallel_edge<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<(u64, Bound<'py, PyDict>)> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, multi::key(key)?);
        let e = self.inner.parallel_edge(&u, &v, &key).py()?;
        Ok((e.weight, attrs_to_dict(py, &e.attrs)?))
    }

    /// Number of parallel edges of a multigraph (GraphKindError for a simple graph).
    #[getter]
    fn parallel_edge_count(&self) -> PyResult<usize> {
        self.inner.parallel_edge_count().py()
    }

    /// Every change of one parallel edge from the root to this version, oldest first:
    /// `(version_id, old, new)` with `(weight, attrs)` states and None while it is absent.
    fn parallel_edge_history<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<Vec<ParallelChange<'py>>> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, multi::key(key)?);
        let history = py.compute(|| self.inner.parallel_edge_history(&u, &v, &key));
        let objects = Objects::default();
        let change = |(id, a, b): (core::VersionId, _, _)| {
            objects.next(py)?;
            Ok((id.to_string(), multi::state(py, &a)?, multi::state(py, &b)?))
        };
        history.py()?.into_iter().map(change).collect()
    }

    /// Content-addressed ID of this version and its whole history (64 hex digits), which for a
    /// merge includes that of the version it merged: equal in every process for equal histories;
    /// the ID under which a Repository stores it.
    #[getter]
    fn commit_id(&self, py: Python<'_>) -> PyResult<String> {
        let snap = self.inner.clone();
        py.compute(move || snap.commit_id().to_string())
    }

    /// The parent version as a Snapshot, rebuilt by undoing this commit, or None for a root.
    fn parent(&self, py: Python<'_>) -> PyResult<Option<PySnapshot>> {
        let snap = self.inner.clone();
        let parent = py.compute(move || snap.parent())?;
        Ok(parent.map(|inner| PySnapshot { inner }))
    }

    /// The version ``version_id`` of this history (this version or an ancestor) as a Snapshot,
    /// rebuilt by undoing the later commits (cost proportional to the changes undone).
    /// LineageError for a version of another lineage or one not on this history (a sibling);
    /// InvalidValueError for a malformed ID.
    fn ancestor(&self, py: Python<'_>, version_id: &str) -> PyResult<PySnapshot> {
        let id = version_id.parse::<core::VersionId>().py()?;
        let snap = self.inner.clone();
        let inner = py.compute(move || snap.ancestor(id)).py()?;
        Ok(PySnapshot { inner })
    }

    /// The newest version of this history whose time is at most ``timestamp``, or None if every
    /// version is later. A commit's time is its timestamp or, without one, that of its nearest
    /// timestamped ancestor; versions with no timestamp on their history count as earliest.
    /// LimitExceededError for a ``timestamp`` outside ``-2**63..=2**63 - 1``.
    fn as_of(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::timestamp)] timestamp: i64,
    ) -> PyResult<Option<PySnapshot>> {
        let snap = self.inner.clone();
        Ok(py
            .compute(move || snap.as_of(timestamp))?
            .map(|inner| PySnapshot { inner }))
    }

    /// The same content as the root of a history of its own: a new version with this version's
    /// content, message and time but no parent, in O(1). A line of commits that never ends keeps
    /// the changes of every one of them; starting a new history now and then frees what came
    /// before, as soon as nothing else refers to it. Indexes of this version move to the new one
    /// and its descendants with ``at``; ``diff`` works across the cut, while ``merge``,
    /// ``rebase`` and ``common_ancestor`` find no common ancestor (LineageError).
    fn without_history(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.without_history(),
        }
    }

    /// The commits from the root to this version as (version_id, timestamp, message), oldest
    /// first (timestamp None for commits without one).
    fn timeline<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let timeline = py.compute(|| self.inner.timeline())?;
        list(
            py,
            timeline
                .iter()
                .map(|(id, t, message)| (id.to_string(), *t, *message)),
        )
    }

    /// Commit message.
    #[getter]
    fn message(&self) -> &str {
        self.inner.message()
    }

    /// Whether edge orientation matters.
    #[getter]
    fn directed(&self) -> bool {
        self.inner.is_directed()
    }

    /// Number of nodes.
    #[getter]
    fn node_count(&self) -> usize {
        self.inner.node_count()
    }

    /// Number of logical edges (a self-loop counts once).
    #[getter]
    fn edge_count(&self) -> usize {
        self.inner.edge_count()
    }

    /// Number of commits between the root and this version.
    #[getter]
    fn depth(&self) -> u64 {
        self.inner.depth()
    }

    /// Membership test (False for unknown IDs).
    fn has_node(&self, id: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(self.inner.has_node(&check_id(id, "node id")?))
    }

    /// Edge test (False for unknown endpoints).
    fn has_edge(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(self.inner.has_edge(&check_id(u, "u")?, &check_id(v, "v")?))
    }

    /// Weight of an existing edge; NodeNotFoundError or EdgeNotFoundError if missing.
    fn weight(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<u64> {
        self.inner
            .weight(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// Node IDs sorted by UTF-8 byte order; with ``data=True``, ``(id, attrs)`` pairs.
    #[pyo3(signature = (data = false))]
    fn nodes<'py>(&self, py: Python<'py>, data: bool) -> PyResult<Bound<'py, PyList>> {
        let snap = self.inner.clone();
        if !data {
            let nodes = py.compute(move || snap.nodes())?;
            return names_to_list(py, &nodes);
        }
        let nodes = py.compute(move || snap.nodes_with_attrs())?;
        let (out, objects) = (PyList::empty(py), Objects::default());
        for (id, attrs) in &nodes {
            objects.next(py)?;
            out.append((&**id, attrs_to_dict(py, attrs)?))?;
        }
        Ok(out)
    }

    /// (u, v, weight) triples sorted by (u, v); undirected edges once with u <= v. With
    /// ``data=True``, ``(u, v, weight, attrs)``.
    #[pyo3(signature = (data = false))]
    fn edges<'py>(&self, py: Python<'py>, data: bool) -> PyResult<Bound<'py, PyList>> {
        let snap = self.inner.clone();
        if !data {
            let edges = py.compute(move || snap.edges())?;
            return edges_to_list(py, &edges);
        }
        let edges = py.compute(move || snap.edges_with_attrs())?;
        let (out, objects) = (PyList::empty(py), Objects::default());
        for (u, v, w, attrs) in &edges {
            objects.next(py)?;
            out.append((&**u, &**v, *w, attrs_to_dict(py, attrs)?))?;
        }
        Ok(out)
    }

    /// Whether any node or edge has an attribute.
    #[getter]
    fn has_attributes(&self) -> bool {
        self.inner.has_attributes()
    }

    /// Attributes of node ``id`` as a new dict (empty if it has none).
    fn node_attrs<'py>(
        &self,
        py: Python<'py>,
        id: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let attrs = self.inner.node_attrs(&check_id(id, "node id")?).py()?;
        attrs_to_dict(py, &attrs)
    }

    /// Attribute ``key`` of node ``id``, or ``default`` if it is not set.
    #[pyo3(signature = (id, key, default = None))]
    fn node_attr<'py>(
        &self,
        py: Python<'py>,
        id: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let value = self
            .inner
            .node_attr(&check_id(id, "node id")?, &check_key(key)?)
            .py()?;
        match (value, default) {
            (Some(v), _) => attrs::value_to_py(py, &v),
            (None, Some(d)) => Ok(d),
            (None, None) => Ok(py.None().into_bound(py)),
        }
    }

    /// Attributes of edge (u, v) as a new dict (empty if it has none; either orientation if
    /// undirected).
    fn edge_attrs<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let attrs = self
            .inner
            .edge_attrs(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()?;
        attrs_to_dict(py, &attrs)
    }

    /// Attribute ``key`` of edge (u, v), or ``default`` if it is not set.
    #[pyo3(signature = (u, v, key, default = None))]
    fn edge_attr<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let value = self
            .inner
            .edge_attr(&check_id(u, "u")?, &check_id(v, "v")?, &check_key(key)?)
            .py()?;
        match (value, default) {
            (Some(x), _) => attrs::value_to_py(py, &x),
            (None, Some(d)) => Ok(d),
            (None, None) => Ok(py.None().into_bound(py)),
        }
    }

    /// Every commit on this version's history that set, changed or removed attribute ``key`` of
    /// node ``id``, oldest first, as (version_id, before, after) with None for not set; a value
    /// of the root version counts as set by the root commit.
    fn node_attr_history<'py>(
        &self,
        py: Python<'py>,
        id: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (id, key) = (check_id(id, "id")?, check_key(key)?);
        let events = py.compute(|| self.inner.node_attr_history(&id, &key))?;
        history_to_list(py, &events)
    }

    /// Like ``node_attr_history`` for attribute ``key`` of edge (u, v) (either orientation if
    /// undirected).
    fn edge_attr_history<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (u, v, key) = (check_id(u, "u")?, check_id(v, "v")?, check_key(key)?);
        let events = py.compute(|| self.inner.edge_attr_history(&u, &v, &key))?;
        history_to_list(py, &events)
    }

    /// Outgoing (neighbor, weight) pairs (incident edges if undirected), sorted by ID.
    fn neighbors<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let u = check_id(u, "u")?;
        let count = self.inner.out_degree(&u).py()?;
        let n = py.look_up(count, || self.inner.neighbors(&u)).py()?;
        list(py, n.iter().map(|(v, w)| (&**v, *w)))
    }

    /// Incoming (neighbor, weight) pairs (same as neighbors if undirected), sorted by ID.
    fn predecessors<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let u = check_id(u, "u")?;
        let count = self.inner.in_degree(&u).py()?;
        let n = py.look_up(count, || self.inner.predecessors(&u)).py()?;
        list(py, n.iter().map(|(v, w)| (&**v, *w)))
    }

    /// Number of outgoing arcs (incident edges if undirected; a self-loop counts once).
    fn out_degree(&self, u: &Bound<'_, PyAny>) -> PyResult<usize> {
        self.inner.out_degree(&check_id(u, "u")?).py()
    }

    /// Number of incoming arcs (same as out_degree if undirected; a self-loop counts once).
    fn in_degree(&self, u: &Bound<'_, PyAny>) -> PyResult<usize> {
        self.inner.in_degree(&check_id(u, "u")?).py()
    }

    /// New independent mutable Graph starting at exactly this version (O(1), shares storage).
    fn branch(&self) -> PyGraph {
        PyGraph::wrap(self.inner.branch())
    }

    /// The commits from the lineage root to this version as (version_id, message) pairs,
    /// oldest first. Metadata only: ancestor graph states are not retained.
    fn history<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let history = py.compute(|| self.inner.history())?;
        list(
            py,
            history
                .iter()
                .map(|(id, message)| (id.to_string(), *message)),
        )
    }

    /// Whether this version is ``other`` or one of its ancestors (False across lineages).
    fn is_ancestor_of(&self, other: PyRef<'_, PySnapshot>) -> bool {
        self.inner.is_ancestor_of(&other.inner)
    }

    /// SHA-256 digest (64 hex characters) of the logical content: directedness, node IDs,
    /// weighted edges and attributes in a canonical encoding. Messages, version IDs and lineages
    /// are not part of it, so equal content gives equal digests everywhere. Computed once, then
    /// cached.
    fn content_digest(&self, py: Python<'_>) -> PyResult<String> {
        let snap = self.inner.clone();
        py.compute(move || snap.content_digest_hex())
    }

    /// Every commit on this version's history that added or removed node ``id``, oldest first,
    /// as (version_id, present_before, present_after); content of the root version counts as
    /// added by the root commit. Empty if the node never existed on this history.
    fn node_history<'py>(
        &self,
        py: Python<'py>,
        id: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let id = check_id(id, "id")?;
        let events = py.compute(|| self.inner.node_history(&id))?;
        list(py, events.iter().map(|(v, b, a)| (v.to_string(), *b, *a)))
    }

    /// Every commit on this version's history that added, removed or reweighted edge (u, v),
    /// oldest first, as (version_id, weight_before, weight_after) with None for absent; an edge
    /// of the root version counts as added by the root commit. Undirected edges match in either
    /// orientation.
    fn edge_history<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        let events = py.compute(|| self.inner.edge_history(&u, &v))?;
        list(py, events.iter().map(|(id, b, a)| (id.to_string(), *b, *a)))
    }

    /// Canonical binary encoding of this version's content (direction, commit message and
    /// timestamp, nodes, edges, weights and attributes; not the lineage). Equal content always
    /// gives equal bytes. See the format specification in the documentation.
    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let snap = self.inner.clone();
        let data = py.compute(move || snap.to_bytes())?;
        Ok(PyBytes::new(py, &data))
    }

    /// Decodes ``to_bytes()`` output (any bytes-like object) into a snapshot that is the root
    /// of a new lineage, carrying the stored commit message. SnapshotFormatError for malformed,
    /// truncated or corrupted input or an unsupported format version.
    #[staticmethod]
    fn from_bytes(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<PySnapshot> {
        snapshot_from_bytes(py, data)
    }

    fn __len__(&self) -> usize {
        self.inner.node_count()
    }

    // False for anything but a `str`; a `str` that cannot be encoded as UTF-8 (a lone
    // surrogate) raises UnicodeEncodeError, like `has_node` and the workspace's membership.
    fn __contains__(&self, id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(id) = id.cast::<PyString>() else {
            return Ok(false);
        };
        Ok(self.inner.has_node(id.to_str()?))
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyIterator>> {
        self.nodes(py, false)?.try_iter()
    }

    fn __reduce__<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<(Bound<'py, PyAny>, (Bound<'py, PyBytes>,))> {
        let restore = py
            .import("chronograph._native")?
            .getattr("_snapshot_from_bytes")?;
        Ok((restore, (self.to_bytes(py)?,)))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other
            .cast::<PySnapshot>()
            .is_ok_and(|o| o.get().inner.same_version(&self.inner))
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.inner.version_id().hash(&mut h);
        h.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "Snapshot(version_id='{}', parent_id={}, message={:?}, directed={}{}, nodes={}, edges={})",
            self.inner.version_id(),
            self.inner
                .parent_id()
                .map_or("None".to_string(), |v| format!("'{v}'")),
            self.inner.message(),
            py_bool(self.inner.is_directed()),
            if self.inner.is_multigraph() {
                ", multigraph=True"
            } else {
                ""
            },
            self.inner.node_count(),
            self.inner.edge_count()
        )
    }
}

fn snapshot_from_bytes(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<PySnapshot> {
    let bytes = buffer_bytes(py, data)?;
    let inner = py
        .compute(move || core::Snapshot::from_bytes(&bytes))
        .py()?;
    Ok(PySnapshot { inner })
}

/// A copy of the bytes of any bytes-like object (any object with the buffer protocol, whatever
/// its element format and shape, read in C order). TypeError for other objects; what a bytes-like
/// object raises comes out as it is.
fn buffer_bytes(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(b) = data.cast::<PyBytes>() {
        return Ok(b.as_bytes().to_vec());
    }
    let view = PyMemoryView::from(data).or_else(|e| {
        // Before Python 3.12 the types with a buffer do not show it, but none of them is written in
        // Python either.
        let refused = e.is_instance_of::<PyTypeError>(py);
        if refused && !data.get_type().hasattr("__buffer__")? {
            return Err(PyTypeError::new_err(format!(
                "data must be a bytes-like object, not {}",
                type_name(data)
            )));
        }
        Err(e)
    })?;
    if let Ok(buffer) = PyBuffer::<u8>::get(&view) {
        return buffer.to_vec(py);
    }
    // Signed bytes, wider elements or other formats: the raw bytes of the elements.
    let bytes = view.call_method0("tobytes")?.cast_into::<PyBytes>()?;
    Ok(bytes.as_bytes().to_vec())
}

/// Pickle support for Snapshot (``Snapshot.from_bytes``).
#[pyfunction]
fn _snapshot_from_bytes(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<PySnapshot> {
    snapshot_from_bytes(py, data)
}

fn sssp_stats<'py>(py: Python<'py>, s: &core::SsspStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("successful_relaxations", s.successful_relaxations)?;
    d.set_item("changed_labels", s.changed_labels)?;
    d.set_item("seed_checks", s.seed_checks)?;
    d.set_item("heap_pushes", s.heap_pushes)?;
    d.set_item("heap_pops", s.heap_pops)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    d.set_item("invalidated_labels", s.invalidated_labels)?;
    d.set_item("densified", s.densified)?;
    Ok(d)
}

/// Immutable shortest-path index for one version (see sssp()). With direction "forward" it holds
/// distances from the root (the source); with "reverse", distances to the root (the target).
#[pyclass(name = "Paths", module = "chronograph", frozen, weakref)]
struct PyPaths {
    inner: core::ShortestPaths,
}

#[pymethods]
impl PyPaths {
    /// Root node ID: the source, or with direction "reverse" the target of every path.
    #[getter]
    fn source(&self) -> String {
        self.inner.source().to_string()
    }

    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// "forward" (distances from the root) or "reverse" (distances to the root).
    #[getter]
    fn direction(&self) -> &'static str {
        self.inner.direction().as_str()
    }

    /// Number of nodes with a finite distance, the root included.
    #[getter]
    fn reachable_count(&self) -> usize {
        self.inner.reachable_count()
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        sssp_stats(py, self.inner.stats())
    }

    /// Exact distance as int, None if unreachable; NodeNotFoundError if the node is not in this
    /// version.
    fn distance_to(&self, node: &Bound<'_, PyAny>) -> PyResult<Option<u128>> {
        self.inner.distance_to(&check_id(node, "node")?).py()
    }

    /// One minimum-cost path in travel order, None if unreachable: [source, ..., node], or with
    /// direction "reverse" [node, ..., target].
    fn path_to<'py>(
        &self,
        py: Python<'py>,
        node: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        let node = check_id(node, "node")?;
        let most = self.inner.snapshot().node_count();
        let path = py.look_up(most, || self.inner.path_to(&node))?.py()?;
        path.map(|p| names_to_list(py, &p)).transpose()
    }

    /// Every finite distance as {node: distance}, in node ID order.
    fn distances<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let me = self.inner.clone();
        let distances = py.compute(move || me.distances())?;
        dict(py, distances.iter().map(|(node, d)| (&**node, *d)))
    }

    /// The shortest-path tree as {node: predecessor} for every reachable node except the root,
    /// in node ID order. With direction "reverse" the value is the next hop towards the target.
    fn tree<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let me = self.inner.clone();
        let tree = py.compute(move || me.tree())?;
        dict(py, tree.iter().map(|(node, pred)| (&**node, &**pred)))
    }

    /// The same index (same labels, version and stats) with another update policy for future
    /// at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyPaths> {
        Ok(PyPaths {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version). Under the "conservative" policy
    /// the update is incremental when every commit on the way only inserts or lowers costs and a
    /// full rebuild with a recorded reason otherwise; the "dynamic" policy also repairs removals
    /// and weight increases incrementally. LineageError for ancestors, siblings or other
    /// lineages; SourceMissingError if the target lacks the root.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyPaths> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyPaths { inner })
    }

    /// Changed distances {node: (old, new)} versus another index with the same root, direction
    /// and lineage (siblings allowed), for nodes present in both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyPaths>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |distance| distance)
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "Paths(source={:?}, direction='{}', policy='{}', version_id='{}', mode='{}')",
            &*self.inner.source(),
            self.inner.direction().as_str(),
            self.inner.policy().as_str(),
            self.inner.version_id(),
            self.inner.mode().as_str()
        )
    }
}

/// Immutable connected-components index of one version (see connectivity()).
#[pyclass(name = "Components", module = "chronograph", frozen, weakref)]
struct PyComponents {
    inner: core::Components,
}

#[pymethods]
impl PyComponents {
    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// Number of connected components (isolated nodes count).
    #[getter]
    fn component_count(&self) -> usize {
        self.inner.component_count()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Whether arc orientation is ignored (weakly connected components).
    #[getter]
    fn weak(&self) -> bool {
        self.inner.options().weak
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let s = self.inner.stats();
        let d = PyDict::new(py);
        d.set_item("mode", s.mode.as_str())?;
        d.set_item("reason", s.reason.as_deref())?;
        d.set_item("version_steps", s.version_steps)?;
        d.set_item("changed_edges", s.changed_edges)?;
        d.set_item("scanned_edges", s.scanned_edges)?;
        d.set_item("added_nodes", s.added_nodes)?;
        d.set_item("removed_nodes", s.removed_nodes)?;
        d.set_item("verified_removals", s.verified_removals)?;
        d.set_item("unions", s.unions)?;
        d.set_item("find_steps", s.find_steps)?;
        d.set_item("copied_blocks", s.copied_blocks)?;
        Ok(d)
    }

    /// Whether u and v are connected (a node is connected to itself). NodeNotFoundError if
    /// missing.
    fn connected(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner
            .connected(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// Number of nodes in u's component. NodeNotFoundError if missing.
    fn component_size(&self, u: &Bound<'_, PyAny>) -> PyResult<usize> {
        self.inner.component_size(&check_id(u, "u")?).py()
    }

    /// The smallest node ID in u's component, which names it: two nodes are connected exactly
    /// when they have the same representative. NodeNotFoundError if missing.
    fn representative(&self, u: &Bound<'_, PyAny>) -> PyResult<String> {
        let name = self.inner.representative(&check_id(u, "u")?).py()?;
        Ok(name.to_string())
    }

    /// Every component as a sorted list of node IDs; components are ordered by their smallest ID.
    fn components<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        let groups = py.compute(move || me.components())?;
        groups_to_list(py, &groups)
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyComponents> {
        Ok(PyComponents {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version); same rules as Paths.at(). Under the
    /// "dynamic" policy edge removals that keep their endpoints connected, and removals of
    /// isolated nodes, are incremental too.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyComponents> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyComponents { inner })
    }

    /// The nodes whose component has another name in another index of the lineage (siblings
    /// allowed), as {node: (old, new)} with the answers of representative(), for nodes present in
    /// both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyComponents>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |name| name.to_string())
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "Components(version_id='{}', component_count={}, weak={}, policy='{}', mode='{}')",
            self.inner.version_id(),
            self.inner.component_count(),
            py_bool(self.inner.options().weak),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Net difference between two snapshots of one lineage (see diff()): nodes, edges, weights and
/// attributes. Usable as a change set for Graph.apply_diff(). Lists produced by diff() are sorted
/// by node IDs (attribute changes then by key), with undirected edges reported as u <= v; a Diff
/// constructed directly keeps the given order.
#[pyclass(name = "Diff", module = "chronograph", frozen)]
struct PyDiff {
    /// Shared, so that native work on a change set (replay, composition, inversion) can take a
    /// handle in O(1) and run with the interpreter detached.
    inner: Arc<core::GraphDiff>,
}

impl From<core::GraphDiff> for PyDiff {
    fn from(inner: core::GraphDiff) -> Self {
        PyDiff {
            inner: Arc::new(inner),
        }
    }
}

/// The seven lists of a Diff, in constructor order (pickling).
type DiffLists<'py> = (
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
    Bound<'py, PyList>,
);

fn extract_names(items: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<Arc<str>>> {
    let mut out = Vec::new();
    if let Some(items) = items {
        let objects = Objects::default();
        let mut iter = items.try_iter()?;
        while let Some(item) = objects.read(items.py(), &mut iter)? {
            out.push(check_id(&item?, "node id")?.into());
        }
    }
    Ok(out)
}

fn extract_weighted(items: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<core::WeightedEdge>> {
    let mut out = Vec::new();
    if let Some(items) = items {
        let objects = Objects::default();
        let mut iter = items.try_iter()?;
        while let Some(item) = objects.read(items.py(), &mut iter)? {
            let (u, v, w) = extract_triple(&item?)?;
            out.push((u.into(), v.into(), w));
        }
    }
    Ok(out)
}

/// An attribute value of a change entry: None means "not set".
fn extract_slot(obj: &Bound<'_, PyAny>, objects: &Objects) -> PyResult<Option<core::Value>> {
    if obj.is_none() {
        Ok(None)
    } else {
        to_value(obj, 0, objects).map(Some)
    }
}

fn extract_node_attr_changes(
    items: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<core::NodeAttrDiff>> {
    let mut out = Vec::new();
    if let Some(items) = items {
        let objects = Objects::default();
        let mut iter = items.try_iter()?;
        while let Some(item) = objects.read(items.py(), &mut iter)? {
            let item = item?;
            check_arity(
                &item,
                4,
                "node attribute changes must be (node, key, old, new)",
            )?;
            out.push((
                check_id(&item.get_item(0)?, "node id")?.into(),
                check_key(&item.get_item(1)?)?.into(),
                extract_slot(&item.get_item(2)?, &objects)?,
                extract_slot(&item.get_item(3)?, &objects)?,
            ));
        }
    }
    Ok(out)
}

fn extract_edge_attr_changes(
    items: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<core::EdgeAttrDiff>> {
    let mut out = Vec::new();
    if let Some(items) = items {
        let objects = Objects::default();
        let mut iter = items.try_iter()?;
        while let Some(item) = objects.read(items.py(), &mut iter)? {
            let item = item?;
            check_arity(
                &item,
                5,
                "edge attribute changes must be (u, v, key, old, new)",
            )?;
            out.push((
                check_id(&item.get_item(0)?, "u")?.into(),
                check_id(&item.get_item(1)?, "v")?.into(),
                check_key(&item.get_item(2)?)?.into(),
                extract_slot(&item.get_item(3)?, &objects)?,
                extract_slot(&item.get_item(4)?, &objects)?,
            ));
        }
    }
    Ok(out)
}

/// Converts an attribute value to Python (`attrs::value_to_py`, or `attrs::value_to_pickle`).
type ValueToPy<'py> = fn(Python<'py>, &core::Value) -> PyResult<Bound<'py, PyAny>>;

impl PyDiff {
    fn node_attr_list<'py>(
        &self,
        py: Python<'py>,
        value: ValueToPy<'py>,
    ) -> PyResult<Bound<'py, PyList>> {
        let slot = |v: &Option<core::Value>| match v {
            Some(v) => value(py, v),
            None => Ok(py.None().into_bound(py)),
        };
        let (out, objects) = (PyList::empty(py), Objects::default());
        for (node, key, old, new) in &self.inner.node_attr_changes {
            objects.next(py)?;
            out.append((&**node, &**key, slot(old)?, slot(new)?))?;
        }
        Ok(out)
    }

    fn edge_attr_list<'py>(
        &self,
        py: Python<'py>,
        value: ValueToPy<'py>,
    ) -> PyResult<Bound<'py, PyList>> {
        let slot = |v: &Option<core::Value>| match v {
            Some(v) => value(py, v),
            None => Ok(py.None().into_bound(py)),
        };
        let (out, objects) = (PyList::empty(py), Objects::default());
        for (u, v, key, old, new) in &self.inner.edge_attr_changes {
            objects.next(py)?;
            out.append((&**u, &**v, &**key, slot(old)?, slot(new)?))?;
        }
        Ok(out)
    }
}

#[pymethods]
impl PyDiff {
    /// A change set from explicit lists: node IDs, ``(u, v, weight)`` triples,
    /// ``(u, v, old_weight, new_weight)`` quadruples, ``(node, key, old, new)`` node attribute
    /// changes and ``(u, v, key, old, new)`` edge attribute changes (None = not set). Validation
    /// of the content (duplicates, conflicts) happens when it is applied.
    #[new]
    #[pyo3(
        signature = (added_nodes = Items::LEFT_OUT, removed_nodes = Items::LEFT_OUT, added_edges = Items::LEFT_OUT, removed_edges = Items::LEFT_OUT, weight_changes = Items::LEFT_OUT, node_attr_changes = Items::LEFT_OUT, edge_attr_changes = Items::LEFT_OUT),
        text_signature = "(added_nodes=(), removed_nodes=(), added_edges=(), removed_edges=(), weight_changes=(), node_attr_changes=(), edge_attr_changes=())"
    )]
    fn new(
        added_nodes: Items<'_>,
        removed_nodes: Items<'_>,
        added_edges: Items<'_>,
        removed_edges: Items<'_>,
        weight_changes: Items<'_>,
        node_attr_changes: Items<'_>,
        edge_attr_changes: Items<'_>,
    ) -> PyResult<Self> {
        let mut changes = Vec::new();
        if let Some(items) = weight_changes.given() {
            for item in cancel::items(items)? {
                let item = item?;
                check_arity(
                    &item,
                    4,
                    "weight changes must be (u, v, old_weight, new_weight)",
                )?;
                changes.push((
                    check_id(&item.get_item(0)?, "u")?.into(),
                    check_id(&item.get_item(1)?, "v")?.into(),
                    check_weight(&item.get_item(2)?)?,
                    check_weight(&item.get_item(3)?)?,
                ));
            }
        }
        Ok(PyDiff::from(core::GraphDiff {
            added_nodes: extract_names(added_nodes.given())?,
            removed_nodes: extract_names(removed_nodes.given())?,
            added_edges: extract_weighted(added_edges.given())?,
            removed_edges: extract_weighted(removed_edges.given())?,
            weight_changes: changes,
            node_attr_changes: extract_node_attr_changes(node_attr_changes.given())?,
            edge_attr_changes: extract_edge_attr_changes(edge_attr_changes.given())?,
        }))
    }

    fn __reduce__<'py>(slf: &Bound<'py, Self>) -> PyResult<(Bound<'py, PyAny>, DiffLists<'py>)> {
        let me = slf.get();
        let py = slf.py();
        Ok((
            slf.get_type().into_any(),
            (
                me.added_nodes(py)?,
                me.removed_nodes(py)?,
                me.added_edges(py)?,
                me.removed_edges(py)?,
                me.weight_changes(py)?,
                me.node_attr_list(py, attrs::value_to_pickle)?,
                me.edge_attr_list(py, attrs::value_to_pickle)?,
            ),
        ))
    }

    /// Nodes present only in the new snapshot.
    #[getter]
    fn added_nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        names_to_list(py, &self.inner.added_nodes)
    }

    /// Nodes present only in the old snapshot.
    #[getter]
    fn removed_nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        names_to_list(py, &self.inner.removed_nodes)
    }

    /// (u, v, weight) edges present only in the new snapshot.
    #[getter]
    fn added_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        edges_to_list(py, &self.inner.added_edges)
    }

    /// (u, v, weight) edges present only in the old snapshot.
    #[getter]
    fn removed_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        edges_to_list(py, &self.inner.removed_edges)
    }

    /// (u, v, old_weight, new_weight) for edges present in both with different weights.
    #[getter]
    fn weight_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        list(
            py,
            self.inner
                .weight_changes
                .iter()
                .map(|(u, v, a, b)| (&**u, &**v, *a, *b)),
        )
    }

    /// (node, key, old, new) for node attributes that differ; None means not set (attributes
    /// of added or removed nodes are listed too).
    #[getter]
    fn node_attr_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.node_attr_list(py, attrs::value_to_py)
    }

    /// (u, v, key, old, new) for edge attributes that differ; None means not set (attributes
    /// of added or removed edges are listed too).
    #[getter]
    fn edge_attr_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.edge_attr_list(py, attrs::value_to_py)
    }

    /// Whether both snapshots have identical logical content.
    #[getter]
    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The change set that undoes this one (``diff(new, old)`` for ``diff(old, new)``).
    fn inverse(&self, py: Python<'_>) -> PyResult<PyDiff> {
        let d = self.inner.clone();
        Ok(PyDiff::from(py.compute(move || d.inverse())?))
    }

    /// The net change of applying this change set and then ``other``, sorted like diff()
    /// output; entries that cancel out disappear. ``directed`` tells how to match edges (for
    /// undirected graphs (u, v) and (v, u) are one edge). InvalidValueError if ``other`` does not
    /// start where this one ends, or if a change set lists a key twice. Set ``multigraph=True``
    /// to compose parallel-edge records without their optional projected edges.
    #[pyo3(signature = (other, *, directed, multigraph=false))]
    fn then(
        &self,
        py: Python<'_>,
        other: PyRef<'_, PyDiff>,
        directed: bool,
        multigraph: bool,
    ) -> PyResult<PyDiff> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let inner = py
            .compute(move || {
                if multigraph {
                    a.then_multigraph(&b, directed)
                } else {
                    a.then(&b, directed)
                }
            })
            .py()?;
        Ok(PyDiff::from(inner))
    }

    fn __len__(&self) -> usize {
        self.inner.len()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other.cast::<PyDiff>().is_ok_and(|o| {
            let other = &o.get().inner;
            Arc::ptr_eq(other, &self.inner) || other == &self.inner
        })
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        let d = &self.inner;
        format!(
            "Diff(added_nodes={}, removed_nodes={}, added_edges={}, removed_edges={}, weight_changes={}, node_attr_changes={}, edge_attr_changes={})",
            d.added_nodes.len(),
            d.removed_nodes.len(),
            d.added_edges.len(),
            d.removed_edges.len(),
            d.weight_changes.len(),
            d.node_attr_changes.len(),
            d.edge_attr_changes.len()
        )
    }
}

/// The rule for nodes that ``implied_nodes`` asks for.
fn rule(implied_nodes: bool) -> core::Nodes {
    if implied_nodes {
        core::Nodes::Implied
    } else {
        core::Nodes::Explicit
    }
}

/// Structural diff old -> new for two snapshots of the same lineage (any relation, including
/// siblings and reverse direction). LineageError for unrelated lineages.
#[pyfunction]
fn diff(
    py: Python<'_>,
    old: PyRef<'_, PySnapshot>,
    new: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (old.inner.clone(), new.inner.clone());
    let inner = py.compute(move || core::diff(&a, &b)).py()?;
    Ok(PyDiff::from(inner))
}

/// Net changes made on ``theirs`` since its lowest common ancestor with ``ours``
/// (``common_ancestor``), which knows parents only. ``merge_changes`` tells what a merge changes,
/// also where the two have been merged before. LineageError for unrelated lineages.
#[pyfunction]
fn diff_since_common_ancestor(
    py: Python<'_>,
    ours: PyRef<'_, PySnapshot>,
    theirs: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (ours.inner.clone(), theirs.inner.clone());
    let inner = py
        .compute(move || core::diff_since_common_ancestor(&a, &b))
        .py()?;
    Ok(PyDiff::from(inner))
}

/// Three-way merge: a new snapshot whose only parent is ``ours`` and which also contains what
/// ``theirs`` has changed since the version that the two have in common. A node, edge or attribute
/// changed on one side takes that side's value; identical changes agree; different changes on both
/// sides, or a combination that is not a valid graph, raise MergeConflictError (with
/// ``.conflicts``). LineageError for versions without a common ancestor. ``timestamp`` is the merge
/// commit's optional timestamp in ``-2**63..=2**63 - 1`` (not earlier than the time of ``ours``).
///
/// The merge commit records ``theirs`` and contains it from then on, with its history: ``revert``
/// can undo the commits it brought in, and a Repository stores them with it. A merge starts from
/// the latest version that both sides contain (``merge_bases``). So a branch can be merged again
/// and again: only what is new comes, and what ``ours`` has undone since stays undone (to have it
/// after all, revert the commit that undid it). ``merge_changes`` tells beforehand what a merge
/// changes. LimitExceededError if two branches have merged each other about 100 times and both had
/// changed one element each time, without a conflict.
///
/// Always pass ``implied_nodes=True`` for versions that hold RDF: then nodes follow from their edges
/// (see ``Graph.apply_diff``), and only what the two sides have done with single triples and single
/// annotations counts. Two versions without isolated nodes give a merge without them, so
/// ``rdf.serialize`` can write it, and ``merge(theirs, ours)`` gives the same content or conflicts as
/// well.
///
/// ``resolve`` settles conflicts instead of raising them; everything else is merged as before.
/// ``"ours"`` or ``"theirs"`` lets that side win every conflict. A function is called with each
/// ``Conflict`` and returns ``"ours"``, ``"theirs"``, a value of its own (``conflict.settle(value)``), or
/// None to leave it: then MergeConflictError lists what is left. Its exceptions come through. Where one
/// side has removed a node or an edge that the other one has changed or linked to, the removal wins or
/// loses as a whole: if it wins, all of that goes, too, and if it loses, the element is there as the
/// other side has it, with its attributes, and a node with those of its edges whose other end is there.
/// So ``merge(a, b, resolve="ours")`` has the content of ``merge(b, a, resolve="theirs")``.
#[pyfunction]
#[pyo3(signature = (
    ours, theirs, message = "", *, timestamp = None, implied_nodes = false, resolve = None
))]
fn merge(
    py: Python<'_>,
    ours: PyRef<'_, PySnapshot>,
    theirs: PyRef<'_, PySnapshot>,
    message: &str,
    #[pyo3(from_py_with = arg::timestamp)] timestamp: Option<i64>,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let (a, b, message) = (
        ours.inner.clone(),
        theirs.inner.clone(),
        message.to_string(),
    );
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, a.is_multigraph(), move |options| {
            core::merge_with(&a, &b, &message, timestamp, options)
        })?;
    Ok(PySnapshot { inner })
}

/// What a merge of ``theirs`` into ``ours`` changes in ``ours``, as a Diff: ``diff(ours, merge(ours,
/// theirs))``, or what the merge cannot decide. A change that is a conflict begins at the value
/// that the two sides started from and not at the one in ``ours``. So ``Graph.apply_diff`` of it on
/// a branch of ``ours`` gives the content of the merge or raises its conflicts. LineageError for
/// versions without a common ancestor.
///
/// With ``implied_nodes=True`` (always for RDF), the same holds for ``merge`` and
/// ``Graph.apply_diff`` with that option. The nodes in the Diff are those that come and go with
/// everything else in it that is no conflict.
///
/// ``resolve`` is that of ``merge``: the Diff is what a merge with it changes, without conflicts, or
/// MergeConflictError lists what it leaves open.
#[pyfunction]
#[pyo3(signature = (ours, theirs, *, implied_nodes = false, resolve = None))]
fn merge_changes(
    py: Python<'_>,
    ours: PyRef<'_, PySnapshot>,
    theirs: PyRef<'_, PySnapshot>,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyDiff> {
    let (a, b) = (ours.inner.clone(), theirs.inner.clone());
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, a.is_multigraph(), move |options| {
            core::merge_changes_with(&a, &b, options)
        })?;
    Ok(PyDiff::from(inner))
}

/// Version IDs of the versions that a merge of ``a`` and ``b`` starts from: those that both contain
/// and that no other such version contains. A version contains itself, the history of its parent
/// and, for a merge, the history of the version it merged. That is one version as a rule, and the
/// ``common_ancestor`` if neither side has merged anything since. There are several, newest first,
/// where branches have merged each other and neither merge contains the other one; then every
/// element starts from what a merge of these versions would give it. LineageError if there is
/// none.
#[pyfunction]
fn merge_bases(
    py: Python<'_>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
) -> PyResult<Vec<String>> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let bases = py.compute(move || core::merge_bases(&a, &b)).py()?;
    Ok(bases.iter().map(ToString::to_string).collect())
}

/// Version ID of the lowest common ancestor of two snapshots of one lineage (one of them if it
/// is an ancestor of the other). It knows parents only; ``merge_bases`` follows merges, too.
/// LineageError for unrelated lineages.
#[pyfunction]
fn common_ancestor(
    py: Python<'_>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
) -> PyResult<String> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let found = py.compute(move || core::common_ancestor(&a, &b)).py()?;
    Ok(found.to_string())
}

/// Replays the commits of ``snapshot`` that ``onto`` does not contain on top of ``onto``, oldest
/// first, keeping their messages and timestamps; returns the new tip (``onto`` itself when there is
/// nothing to replay). Those are the commits after the common ancestor, without the ones that
/// ``onto`` has got through a merge. A merge among them is made again and brings what the new base
/// does not have yet. ReplayConflictError (with ``.version_id`` and ``.conflicts``) names the first
/// commit that does not apply; InvalidValueError if a replayed timestamp would precede the new
/// base. The original versions are unchanged. ``implied_nodes=True`` (always for RDF) lets nodes
/// follow from their edges, see ``Graph.apply_diff``; a merge that needs it is made again like that
/// in any case. ``resolve`` settles the conflicts of each commit as in ``merge``: ``"ours"`` is what the
/// new base has by then, and ``"theirs"`` the commit that is replayed.
#[pyfunction]
#[pyo3(signature = (snapshot, onto, *, implied_nodes = false, resolve = None))]
fn rebase(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    onto: PyRef<'_, PySnapshot>,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let (a, b) = (snapshot.inner.clone(), onto.inner.clone());
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, a.is_multigraph(), move |options| {
            core::rebase_with(&a, &b, options)
        })?;
    Ok(PySnapshot { inner })
}

/// Corrects version ``version_id`` of ``snapshot``'s history: a new commit on top of it applies
/// ``changes`` (a Diff, three-way rule) with ``message``, and the later commits up to
/// ``snapshot`` are replayed on it (see ``rebase``). Returns the corrected tip; the original
/// history is unchanged. ``implied_nodes=True`` (always for RDF) lets nodes follow from their edges
/// for both, see ``Graph.apply_diff``. ``resolve`` settles the conflicts of the correction and of the
/// commits after it as in ``merge`` and ``rebase``.
#[pyfunction]
#[pyo3(signature = (
    snapshot, version_id, changes, message = "amend", *, implied_nodes = false, resolve = None
))]
fn amend(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    version_id: &str,
    changes: PyRef<'_, PyDiff>,
    message: &str,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let id = version_id.parse::<core::VersionId>().py()?;
    let (s, d, m) = (
        snapshot.inner.clone(),
        changes.inner.clone(),
        message.to_owned(),
    );
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, s.is_multigraph(), move |options| {
            core::amend_with(&s, id, &d, &m, options)
        })?;
    Ok(PySnapshot { inner })
}

/// Undoes commit ``version_id`` with a new commit on top of ``snapshot``: the inverse of that
/// commit's own changes, ``diff(commit, parent)``, applied with the three-way rule (later changes
/// to the same elements raise MergeConflictError). The commit is ``snapshot`` itself, an
/// ancestor, or one that a merge brought in (in the history of a version merged into
/// ``snapshot`` or an ancestor). LineageError for a commit of another lineage or one
/// ``snapshot`` does not contain; InvalidValueError for the root. ``implied_nodes=True`` (always for
/// RDF) lets nodes follow from their edges, see ``Graph.apply_diff``: a commit that has introduced a
/// term can be undone although later triples use it, and the term stays with them. ``resolve`` settles
/// conflicts as in ``merge``: ``"ours"`` keeps what is there now, and ``"theirs"`` brings back what was
/// there before the commit.
#[pyfunction]
#[pyo3(signature = (
    snapshot, version_id, message = "revert", *, implied_nodes = false, resolve = None
))]
fn revert(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    version_id: &str,
    message: &str,
    implied_nodes: bool,
    resolve: Option<&Bound<'_, PyAny>>,
) -> PyResult<PySnapshot> {
    let id = version_id.parse::<core::VersionId>().py()?;
    let (s, m) = (snapshot.inner.clone(), message.to_owned());
    let inner =
        Resolve::read(resolve)?.run(py, implied_nodes, s.is_multigraph(), move |options| {
            core::revert_with(&s, id, &m, options)
        })?;
    Ok(PySnapshot { inner })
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

/// Builds a persistent shortest-path index (Dijkstra, mode "build"). ``policy`` selects which
/// changes later at() calls repair incrementally ("conservative": insertions and cost decreases;
/// "dynamic": removals and cost increases too). ``direction="reverse"`` indexes distances *to*
/// ``source`` instead of from it.
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, policy = "conservative", direction = "forward"))]
fn sssp(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    policy: &str,
    direction: &str,
) -> PyResult<PyPaths> {
    let options = core::SsspOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_direction(parse_direction(direction)?);
    let (snap, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let inner = py
        .compute(move || core::ShortestPaths::build_with(&snap, &s, options))
        .py()?;
    Ok(PyPaths { inner })
}

/// Builds a connectivity index. Directed graphs require ``weak=True`` (weakly connected
/// components; GraphKindError otherwise). ``policy`` works as for sssp().
#[pyfunction]
#[pyo3(signature = (snapshot, *, policy = "conservative", weak = false))]
fn connectivity(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    policy: &str,
    weak: bool,
) -> PyResult<PyComponents> {
    let options = core::ConnectivityOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_weak(weak);
    let snap = snapshot.inner.clone();
    let inner = py
        .compute(move || core::Components::build_with(&snap, options))
        .py()?;
    Ok(PyComponents { inner })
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

/// Structural diff old -> new by comparing content: works for snapshots of any lineages (for
/// example after Snapshot.from_bytes()), with the same result as diff() within one lineage.
/// O(n log n + m), plus O(m log(d + 1)) for maximum degree d and the size of the
/// attributes if either snapshot has attributes. GraphKindError for different graph kinds.
#[pyfunction]
fn diff_by_content(
    py: Python<'_>,
    old: PyRef<'_, PySnapshot>,
    new: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (old.inner.clone(), new.inner.clone());
    let inner = py.compute(move || core::diff_by_content(&a, &b)).py()?;
    Ok(PyDiff::from(inner))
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

fn strong_stats<'py>(py: Python<'py>, s: &core::StrongStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("added_nodes", s.added_nodes)?;
    d.set_item("removed_nodes", s.removed_nodes)?;
    d.set_item("ordered_insertions", s.ordered_insertions)?;
    d.set_item("searched_insertions", s.searched_insertions)?;
    d.set_item("merged_components", s.merged_components)?;
    d.set_item("relabelled_components", s.relabelled_components)?;
    d.set_item("verified_removals", s.verified_removals)?;
    d.set_item("tree_repairs", s.tree_repairs)?;
    d.set_item("recomputed_components", s.recomputed_components)?;
    d.set_item("find_steps", s.find_steps)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// Immutable strongly-connected-components index of one directed version (see
/// strong_components()).
#[pyclass(name = "StrongComponents", module = "chronograph", frozen, weakref)]
struct PyStrongComponents {
    inner: core::StrongComponents,
}

#[pymethods]
impl PyStrongComponents {
    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// Number of strongly connected components.
    #[getter]
    fn component_count(&self) -> usize {
        self.inner.component_count()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        strong_stats(py, self.inner.stats())
    }

    /// Whether u and v lie in the same strongly connected component. NodeNotFoundError if
    /// missing.
    fn strongly_connected(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner
            .strongly_connected(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// Number of nodes in u's strongly connected component. NodeNotFoundError if missing.
    fn component_size(&self, u: &Bound<'_, PyAny>) -> PyResult<usize> {
        self.inner.component_size(&check_id(u, "u")?).py()
    }

    /// The smallest node ID in u's component, which names it: two nodes are strongly connected
    /// exactly when they have the same representative. NodeNotFoundError if missing.
    fn representative(&self, u: &Bound<'_, PyAny>) -> PyResult<String> {
        let name = self.inner.representative(&check_id(u, "u")?).py()?;
        Ok(name.to_string())
    }

    /// Whether a directed path leads from u to v (every node reaches itself). Uses the
    /// components' topological order to rule paths out or bound the search.
    fn reaches(
        &self,
        py: Python<'_>,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let (me, a, b) = (self.inner.clone(), check_id(u, "u")?, check_id(v, "v")?);
        py.compute(move || me.reaches(&a, &b)).py()
    }

    /// Whether the version has no directed cycle (no multi-node component and no self-loop).
    fn is_acyclic(&self) -> bool {
        self.inner.is_acyclic()
    }

    /// Every component as a sorted list of node IDs, ordered by smallest ID (the format of
    /// strongly_connected_components()).
    fn components<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        let groups = py.compute(move || me.components())?;
        groups_to_list(py, &groups)
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyStrongComponents> {
        Ok(PyStrongComponents {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are repaired too (removals inside a component are bypassed
    /// or the component is recomputed locally).
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyStrongComponents> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyStrongComponents { inner })
    }

    /// The nodes whose component has another name in another index of the lineage (siblings
    /// allowed), as {node: (old, new)} with the answers of representative(), for nodes present in
    /// both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyStrongComponents>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |name| name.to_string())
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "StrongComponents(version_id='{}', component_count={}, acyclic={}, policy='{}', mode='{}')",
            self.inner.version_id(),
            self.inner.component_count(),
            py_bool(self.inner.is_acyclic()),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Builds an incremental strongly-connected-components index of a directed graph.
/// GraphKindError for undirected graphs (use connectivity()). ``policy`` works as for sssp().
#[pyfunction]
#[pyo3(signature = (snapshot, *, policy = "conservative"))]
fn strong_components(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    policy: &str,
) -> PyResult<PyStrongComponents> {
    let (snap, policy) = (snapshot.inner.clone(), parse_policy(policy)?);
    let inner = py
        .compute(move || core::StrongComponents::build_with(&snap, policy))
        .py()?;
    Ok(PyStrongComponents { inner })
}

fn triangle_stats<'py>(py: Python<'py>, s: &core::TriangleStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("inserted_edges", s.inserted_edges)?;
    d.set_item("removed_edges", s.removed_edges)?;
    d.set_item("changed_triangles", s.changed_triangles)?;
    d.set_item("changed_nodes", s.changed_nodes)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// Immutable triangle-count index of one undirected version (see triangles()).
#[pyclass(name = "Triangles", module = "chronograph", frozen, weakref)]
struct PyTriangles {
    inner: core::Triangles,
}

#[pymethods]
impl PyTriangles {
    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// Number of triangles in the version.
    #[getter]
    fn triangle_count(&self) -> u64 {
        self.inner.triangle_count()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        triangle_stats(py, self.inner.stats())
    }

    /// Number of triangles containing ``node``. NodeNotFoundError if missing.
    fn triangles(&self, node: &Bound<'_, PyAny>) -> PyResult<u64> {
        self.inner.triangles(&check_id(node, "node")?).py()
    }

    /// Local clustering coefficient of ``node``: 2t / (d (d - 1)) with d the number of
    /// neighbors other than itself; 0.0 when d < 2. NodeNotFoundError if missing.
    fn clustering(&self, node: &Bound<'_, PyAny>) -> PyResult<f64> {
        self.inner.clustering(&check_id(node, "node")?).py()
    }

    /// Mean local clustering coefficient over all nodes (0.0 for an empty graph).
    fn average_clustering(&self, py: Python<'_>) -> PyResult<f64> {
        py.compute(|| self.inner.average_clustering())
    }

    /// Three times the number of triangles divided by the number of connected triples.
    fn transitivity(&self, py: Python<'_>) -> PyResult<f64> {
        py.compute(|| self.inner.transitivity())
    }

    /// {node: triangle count} for every node.
    fn node_triangles<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let counts = py.compute(|| self.inner.node_triangles())?;
        dict(py, counts.iter().map(|(n, t)| (&**n, *t)))
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyTriangles> {
        Ok(PyTriangles {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are too.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyTriangles> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyTriangles { inner })
    }

    /// Changed triangle counts {node: (old, new)} versus another index of the lineage (siblings
    /// allowed), for nodes present in both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyTriangles>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |count| count)
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "Triangles(version_id='{}', triangle_count={}, policy='{}', mode='{}')",
            self.inner.version_id(),
            self.inner.triangle_count(),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Builds an incremental triangle-count index of an undirected graph (self-loops ignored).
/// GraphKindError for directed graphs. ``policy`` works as for sssp().
#[pyfunction]
#[pyo3(signature = (snapshot, *, policy = "conservative"))]
fn triangles(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    policy: &str,
) -> PyResult<PyTriangles> {
    let (snap, policy) = (snapshot.inner.clone(), parse_policy(policy)?);
    let inner = py
        .compute(move || core::Triangles::build_with(&snap, policy))
        .py()?;
    Ok(PyTriangles { inner })
}

fn core_stats<'py>(py: Python<'py>, s: &core::CoreStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("inserted_edges", s.inserted_edges)?;
    d.set_item("removed_edges", s.removed_edges)?;
    d.set_item("candidates", s.candidates)?;
    d.set_item("promoted", s.promoted)?;
    d.set_item("demoted", s.demoted)?;
    d.set_item("relabeled_nodes", s.relabeled_nodes)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// Immutable core-number (k-core) index of one undirected version (see core_numbers()).
#[pyclass(name = "CoreNumbers", module = "chronograph", frozen, weakref)]
struct PyCoreNumbers {
    inner: core::CoreNumbers,
}

#[pymethods]
impl PyCoreNumbers {
    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// The largest core number (degeneracy); 0 without edges.
    #[getter]
    fn degeneracy(&self) -> u32 {
        self.inner.degeneracy()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        core_stats(py, self.inner.stats())
    }

    /// Core number of ``node``. NodeNotFoundError if missing.
    fn core_number(&self, node: &Bound<'_, PyAny>) -> PyResult<u32> {
        self.inner.core_number(&check_id(node, "node")?).py()
    }

    /// Nodes of the k-core (core number at least k), sorted by ID. LimitExceededError for a ``k``
    /// outside ``0..=2**32 - 1``.
    fn k_core<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = arg::k)] k: u32,
    ) -> PyResult<Bound<'py, PyList>> {
        names_to_list(py, &py.compute(|| self.inner.k_core(k))?)
    }

    /// Number of nodes in the k-core (``k`` as for ``k_core``).
    fn k_core_size(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::k)] k: u32,
    ) -> PyResult<usize> {
        py.look_up(self.inner.degeneracy() as usize, || {
            self.inner.k_core_size(k)
        })
    }

    /// {node: core number} for every node.
    fn core_numbers<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let cores = py.compute(|| self.inner.core_numbers())?;
        dict(py, cores.iter().map(|(n, c)| (&**n, *c)))
    }

    /// The same index with another update policy for future at() calls.
    fn with_policy(&self, policy: &str) -> PyResult<PyCoreNumbers> {
        Ok(PyCoreNumbers {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are too.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyCoreNumbers> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyCoreNumbers { inner })
    }

    /// Changed core numbers {node: (old, new)} versus another index of the lineage (siblings
    /// allowed), for nodes present in both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyCoreNumbers>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |core| core)
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "CoreNumbers(version_id='{}', degeneracy={}, policy='{}', mode='{}')",
            self.inner.version_id(),
            self.inner.degeneracy(),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Builds an incremental core-number (k-core) index of an undirected graph (self-loops
/// ignored). GraphKindError for directed graphs. ``policy`` works as for sssp().
#[pyfunction]
#[pyo3(signature = (snapshot, *, policy = "conservative"))]
fn core_numbers(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    policy: &str,
) -> PyResult<PyCoreNumbers> {
    let (snap, policy) = (snapshot.inner.clone(), parse_policy(policy)?);
    let inner = py
        .compute(move || core::CoreNumbers::build_with(&snap, policy))
        .py()?;
    Ok(PyCoreNumbers { inner })
}

fn flow_stats<'py>(py: Python<'py>, s: &core::FlowStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("phases", s.phases)?;
    d.set_item("augmenting_paths", s.augmenting_paths)?;
    d.set_item("repaired_pairs", s.repaired_pairs)?;
    d.set_item("reused_cut", s.reused_cut)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// Immutable maximum-flow index of one version from one source to one sink (see max_flow()).
#[pyclass(name = "MaxFlow", module = "chronograph", frozen, weakref)]
struct PyMaxFlow {
    inner: core::MaxFlow,
}

#[pymethods]
impl PyMaxFlow {
    /// Source node ID.
    #[getter]
    fn source(&self) -> String {
        self.inner.source().to_string()
    }

    /// Sink node ID.
    #[getter]
    fn sink(&self) -> String {
        self.inner.sink().to_string()
    }

    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// Value of a maximum flow (an exact int; it can exceed 2**64 - 1).
    #[getter]
    fn value(&self) -> u128 {
        self.inner.value()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        flow_stats(py, self.inner.stats())
    }

    /// Source side of the minimal minimum cut (nodes reachable from the source in the residual
    /// graph), sorted. The same for every maximum flow.
    fn source_side<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        names_to_list(py, &py.compute(|| self.inner.source_side())?)
    }

    /// Whether ``node`` is on the source side of the minimal minimum cut. NodeNotFoundError if
    /// missing.
    fn on_source_side(&self, node: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner.on_source_side(&check_id(node, "node")?).py()
    }

    /// Edges of the minimal minimum cut as (source-side node, sink-side node, capacity),
    /// sorted; the capacities add up to ``value``.
    fn cut_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        edges_to_list(py, &py.compute(|| self.inner.cut_edges())?)
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyMaxFlow> {
        Ok(PyMaxFlow {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version), continuing from the previous flow.
    /// Insertions and capacity increases are incremental; with the "dynamic" policy removals and
    /// capacity decreases are repaired too. SourceMissingError / SinkMissingError if a terminal
    /// was removed.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyMaxFlow> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyMaxFlow { inner })
    }

    /// The nodes that change sides of the minimal minimum cut versus another index with the same
    /// source, sink and lineage (siblings allowed), as {node: (old, new)} with the answers of
    /// on_source_side(), for nodes present in both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyMaxFlow>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |side| side)
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "MaxFlow(source={:?}, sink={:?}, value={}, version_id='{}', policy='{}', mode='{}')",
            &*self.inner.source(),
            &*self.inner.sink(),
            self.inner.value(),
            self.inner.version_id(),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Builds a maximum-flow index: edge weights are capacities (both directions for undirected
/// edges). InvalidValueError if source and sink are the same node. ``policy`` selects which
/// changes later at() calls handle incrementally ("conservative": insertions and capacity
/// increases; "dynamic": removals and decreases too).
#[pyfunction]
#[pyo3(signature = (snapshot, source, sink, *, policy = "conservative"))]
fn max_flow(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    sink: &Bound<'_, PyAny>,
    policy: &str,
) -> PyResult<PyMaxFlow> {
    let snap = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(sink, "sink")?);
    let policy = parse_policy(policy)?;
    let inner = py
        .compute(move || core::MaxFlow::build_with(&snap, &s, &t, policy))
        .py()?;
    Ok(PyMaxFlow { inner })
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
    m.add_class::<PyPaths>()?;
    m.add_class::<PyComponents>()?;
    m.add_class::<PyDiff>()?;
    m.add_class::<PyStrongComponents>()?;
    m.add_class::<PyTriangles>()?;
    m.add_class::<PyCoreNumbers>()?;
    m.add_class::<PyMaxFlow>()?;
    m.add_class::<repo::PyRepository>()?;
    m.add_class::<repo::PyTransaction>()?;
    m.add_class::<repo::PyCommitInfo>()?;
    m.add_class::<repo::PyGcReport>()?;
    m.add_class::<repo::PyRemoteRepository>()?;
    m.add_class::<repo::PyRepositoryServer>()?;
    m.add_class::<cancel::PyCancellationToken>()?;
    m.add_class::<cancel::PyCancellation>()?;
    m.add_function(wrap_pyfunction!(repo::_open_repository, m)?)?;
    m.add_function(wrap_pyfunction!(repo::_open_remote_repository, m)?)?;
    m.add_function(wrap_pyfunction!(_draft, m)?)?;
    m.add_function(wrap_pyfunction!(cancel::_watched, m)?)?;
    m.add_function(wrap_pyfunction!(_query, m)?)?;
    m.add_class::<incremental::PyPageRankIndex>()?;
    m.add_class::<incremental::PyLocalIndex>()?;
    m.add_function(wrap_pyfunction!(incremental::pagerank_index, m)?)?;
    m.add_function(wrap_pyfunction!(incremental::local_index, m)?)?;
    m.add_class::<spanning::PySpanningForest>()?;
    m.add_function(wrap_pyfunction!(spanning::spanning_forest, m)?)?;
    dominators::register(m)?;
    datalog::register(m)?;
    query::register(m)?;
    standing::register(m)?;
    m.add_function(wrap_pyfunction!(diff, m)?)?;
    m.add_function(wrap_pyfunction!(common_ancestor, m)?)?;
    m.add_function(wrap_pyfunction!(diff_since_common_ancestor, m)?)?;
    m.add_function(wrap_pyfunction!(merge_bases, m)?)?;
    m.add_function(wrap_pyfunction!(merge_changes, m)?)?;
    m.add_function(wrap_pyfunction!(merge, m)?)?;
    m.add_function(wrap_pyfunction!(rebase, m)?)?;
    m.add_function(wrap_pyfunction!(amend, m)?)?;
    m.add_function(wrap_pyfunction!(revert, m)?)?;
    m.add_function(wrap_pyfunction!(bfs, m)?)?;
    m.add_function(wrap_pyfunction!(dfs, m)?)?;
    m.add_function(wrap_pyfunction!(shortest_path, m)?)?;
    m.add_function(wrap_pyfunction!(sssp, m)?)?;
    m.add_function(wrap_pyfunction!(connectivity, m)?)?;
    m.add_function(wrap_pyfunction!(strongly_connected_components, m)?)?;
    m.add_function(wrap_pyfunction!(topological_sort, m)?)?;
    m.add_function(wrap_pyfunction!(minimum_spanning_forest, m)?)?;
    m.add_function(wrap_pyfunction!(_snapshot_from_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(attrs::_float_from_bits, m)?)?;
    m.add_function(wrap_pyfunction!(diff_by_content, m)?)?;
    m.add_function(wrap_pyfunction!(bridges, m)?)?;
    m.add_function(wrap_pyfunction!(articulation_points, m)?)?;
    m.add_function(wrap_pyfunction!(dominator_tree, m)?)?;
    m.add_function(wrap_pyfunction!(_pagerank, m)?)?;
    m.add_function(wrap_pyfunction!(_label_propagation, m)?)?;
    m.add_function(wrap_pyfunction!(strong_components, m)?)?;
    m.add_function(wrap_pyfunction!(triangles, m)?)?;
    m.add_function(wrap_pyfunction!(core_numbers, m)?)?;
    m.add_function(wrap_pyfunction!(max_flow, m)?)?;
    arrow::register(m)?;
    csr::register(m)?;
    algorithms::register(m)?;
    lp::register(m)?;
    rdf::register(m)?;
    shacl::register(m)?;
    ontology::register(m)?;
    sparql::register(m)?;
    Ok(())
}
