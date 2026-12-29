//! The mutable workspace: ``Graph``.

use std::ops::{Deref, DerefMut};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};

use chronograph_core as core;
use pyo3::exceptions::{PyException, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::sync::MutexExt;
use pyo3::types::{PyDict, PyList, PyString};

use crate::attrs::{attrs_to_dict, check_key, extract_attrs, to_value};
use crate::cancel::{Compute, Objects};
use crate::resolve::Resolve;
use crate::{
    IntoPyResult, PyDiff, PySnapshot, Weight, arg, attrs, cancel, cannot_pickle, check_id, exc,
    extract_pair, extract_triple, multi, py_bool, to_py_err,
};

/// A mutable working branch. ``Graph(directed=True)`` starts a new lineage; ``Snapshot.branch()``
/// starts a workspace at an existing version. Edits are staged until ``commit()``. ``len(g)`` is
/// the number of nodes and ``id in g`` tests membership. Calls on one Graph from several threads
/// are serialized (each call is atomic); prefer one Graph per thread and share Snapshots.
#[pyclass(name = "Graph", module = "chronograph", frozen, weakref)]
pub(crate) struct PyGraph {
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
    pub(crate) fn wrap(graph: core::Graph) -> Self {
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
    pub(crate) fn taken<T>(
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
    pub(crate) fn edit<T: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce() -> T + Send,
    ) -> PyResult<T> {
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
pub(crate) fn _draft(py: Python<'_>, directed: bool, multigraph: bool) -> PyResult<PyGraph> {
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
    /// Weights accept ``__index__`` (including NumPy integers), not bool or float.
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
        Ok(PySnapshot::from(inner))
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
