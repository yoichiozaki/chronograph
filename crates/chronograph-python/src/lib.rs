//! Python bindings for `chronograph-core` (`chronograph._native`).
//!
//! The extension only converts arguments and results; all graph semantics live in the core
//! crate. Pure-Rust work that can take noticeable time (traversals, shortest paths, index
//! updates, diffs, bulk edge insertion) runs with the interpreter detached, after every native
//! reference it needs has been cloned into owned values.

use std::sync::Arc;

use chronograph_core as core;
use pyo3::exceptions::{PyKeyError, PyOverflowError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PyString, PyTuple};

fn to_py_err(e: core::Error) -> PyErr {
    match e {
        core::Error::NodeNotFound(id) => PyKeyError::new_err(id),
        core::Error::EdgeNotFound(u, v) => PyKeyError::new_err(((u, v),)),
        other => match other.kind() {
            core::ErrorKind::NotFound => PyKeyError::new_err(other.to_string()),
            core::ErrorKind::Overflow => PyOverflowError::new_err(other.to_string()),
            _ => PyValueError::new_err(other.to_string()),
        },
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

fn check_weight(obj: &Bound<'_, PyAny>) -> PyResult<u64> {
    if obj.is_instance_of::<PyBool>() || !obj.is_instance_of::<PyInt>() {
        return Err(PyTypeError::new_err(format!(
            "weight must be an int, not {}",
            type_name(obj)
        )));
    }
    if obj.lt(0)? {
        return Err(PyValueError::new_err("weight must be nonnegative"));
    }
    if obj.gt(u64::MAX)? {
        return Err(PyOverflowError::new_err("weight must be at most 2**64 - 1"));
    }
    obj.extract::<u64>()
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

fn names_to_list<'py>(py: Python<'py>, names: Vec<Arc<str>>) -> PyResult<Bound<'py, PyList>> {
    PyList::new(py, names.iter().map(|n| &**n))
}

fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// A mutable working branch. ``Graph(directed=True)`` starts a new lineage; ``Snapshot.branch()``
/// starts a workspace at an existing version. Edits are staged until ``commit()``.
#[pyclass(name = "Graph", module = "chronograph", weakref)]
struct PyGraph {
    inner: core::Graph,
}

#[pymethods]
impl PyGraph {
    #[new]
    #[pyo3(signature = (directed = true))]
    fn new(directed: bool) -> Self {
        PyGraph {
            inner: core::Graph::new(directed),
        }
    }

    /// Whether edge orientation matters.
    #[getter]
    fn directed(&self) -> bool {
        self.inner.is_directed()
    }

    /// Number of nodes in the working state.
    #[getter]
    fn node_count(&self) -> usize {
        self.inner.node_count()
    }

    /// Number of logical edges in the working state (a self-loop counts once).
    #[getter]
    fn edge_count(&self) -> usize {
        self.inner.edge_count()
    }

    /// Version this workspace was branched from or last committed (None before the first commit).
    #[getter]
    fn parent_id(&self) -> Option<String> {
        self.inner.parent_id().map(|v| v.to_string())
    }

    /// Whether any edit succeeded since the last commit.
    #[getter]
    fn uncommitted(&self) -> bool {
        self.inner.has_uncommitted_edits()
    }

    /// Adds an isolated node. ValueError for an empty or existing ID, TypeError for non-str IDs.
    fn add_node(&mut self, id: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = check_id(id, "node id")?;
        self.inner.add_node(&id).py()
    }

    /// Removes a node and all incident edges. KeyError if missing.
    fn remove_node(&mut self, id: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = check_id(id, "node id")?;
        self.inner.remove_node(&id).py()
    }

    /// Adds an edge (default weight 1). KeyError for missing endpoints, ValueError if it exists.
    #[pyo3(signature = (u, v, weight = Weight(1)))]
    fn add_edge(
        &mut self,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        weight: Weight,
    ) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        self.inner.add_edge(&u, &v, weight.0).py()
    }

    /// Removes an existing edge. KeyError if missing.
    fn remove_edge(&mut self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        self.inner.remove_edge(&u, &v).py()
    }

    /// Changes the weight of an existing edge. KeyError if missing.
    fn set_weight(
        &mut self,
        u: &Bound<'_, PyAny>,
        v: &Bound<'_, PyAny>,
        weight: Weight,
    ) -> PyResult<()> {
        let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
        self.inner.set_weight(&u, &v, weight.0).py()
    }

    /// Adds every node from an iterable atomically. The iterable is consumed first, then the
    /// batch is validated (types, empty IDs, duplicates, existing nodes) and applied in one native
    /// call. Any error, including one raised by the iterable itself, leaves the graph unchanged.
    fn add_nodes(slf: &Bound<'_, Self>, ids: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut batch = Vec::new();
        for item in ids.try_iter()? {
            batch.push(check_id(&item?, "node id")?);
        }
        slf.borrow_mut().inner.add_nodes(batch).py()
    }

    /// Adds edges from an iterable of ``(u, v, weight)`` triples atomically (same rules as
    /// ``add_nodes``; for undirected graphs duplicates in either orientation are rejected).
    /// For very large imports pass bounded chunks, for example 1,000,000 edges per call.
    fn add_edges(slf: &Bound<'_, Self>, edges: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let mut batch: Vec<(String, String, u64)> = Vec::new();
        for item in edges.try_iter()? {
            let item = item?;
            if !(item.is_instance_of::<PyTuple>() || item.is_instance_of::<PyList>())
                || item.len()? != 3
            {
                return Err(PyTypeError::new_err(format!(
                    "edges must be (u, v, weight) triples, got {}",
                    type_name(&item)
                )));
            }
            let u = check_id(&item.get_item(0)?, "u")?;
            let v = check_id(&item.get_item(1)?, "v")?;
            let w = check_weight(&item.get_item(2)?)?;
            batch.push((u, v, w));
        }
        let mut guard = slf.borrow_mut();
        let graph = &mut guard.inner;
        py.detach(move || graph.add_edges(batch)).py()
    }

    /// Whether the node exists in the working state.
    fn has_node(&self, id: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(self.inner.has_node(&check_id(id, "node id")?))
    }

    /// Whether the edge exists in the working state.
    fn has_edge(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(self.inner.has_edge(&check_id(u, "u")?, &check_id(v, "v")?))
    }

    /// Weight of an existing edge in the working state.
    fn weight(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<u64> {
        self.inner
            .weight(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// Freezes the working state into a new immutable Snapshot (even if nothing changed).
    #[pyo3(signature = (message = ""))]
    fn commit(&mut self, message: &str) -> PySnapshot {
        PySnapshot {
            inner: self.inner.commit(message),
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "Graph(directed={}, nodes={}, edges={}, parent_id={}, uncommitted={})",
            py_bool(self.inner.is_directed()),
            self.inner.node_count(),
            self.inner.edge_count(),
            self.inner
                .parent_id()
                .map_or("None".to_string(), |v| format!("'{v}'")),
            py_bool(self.inner.has_uncommitted_edits()),
        )
    }
}

/// An immutable committed version. Only snapshots are algorithm inputs. A snapshot stays valid
/// after the workspace that produced it is gone.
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

    /// Weight of an existing edge; KeyError if a node or the edge is missing.
    fn weight(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<u64> {
        self.inner
            .weight(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// Node IDs sorted by UTF-8 byte order.
    fn nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let snap = self.inner.clone();
        let nodes = py.detach(move || snap.nodes());
        names_to_list(py, nodes)
    }

    /// (u, v, weight) triples sorted by (u, v); undirected edges once with u <= v.
    fn edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let snap = self.inner.clone();
        let edges = py.detach(move || snap.edges());
        PyList::new(py, edges.iter().map(|(u, v, w)| (&**u, &**v, *w)))
    }

    /// Outgoing (neighbor, weight) pairs (incident edges if undirected), sorted by ID.
    fn neighbors<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let n = self.inner.neighbors(&check_id(u, "u")?).py()?;
        PyList::new(py, n.iter().map(|(v, w)| (&**v, *w)))
    }

    /// Incoming (neighbor, weight) pairs (same as neighbors if undirected), sorted by ID.
    fn predecessors<'py>(
        &self,
        py: Python<'py>,
        u: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let n = self.inner.predecessors(&check_id(u, "u")?).py()?;
        PyList::new(py, n.iter().map(|(v, w)| (&**v, *w)))
    }

    /// New independent mutable Graph starting at exactly this version (O(1), shares storage).
    fn branch(&self) -> PyGraph {
        PyGraph {
            inner: self.inner.branch(),
        }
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
            "Snapshot(version_id='{}', parent_id={}, message={:?}, directed={}, nodes={}, edges={})",
            self.inner.version_id(),
            self.inner
                .parent_id()
                .map_or("None".to_string(), |v| format!("'{v}'")),
            self.inner.message(),
            py_bool(self.inner.is_directed()),
            self.inner.node_count(),
            self.inner.edge_count()
        )
    }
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
    Ok(d)
}

/// Immutable single-source shortest-path index for one version (see sssp()).
#[pyclass(name = "Paths", module = "chronograph", frozen, weakref)]
struct PyPaths {
    inner: core::ShortestPaths,
}

#[pymethods]
impl PyPaths {
    /// Source node ID.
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

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        sssp_stats(py, self.inner.stats())
    }

    /// Exact distance as int, None if unreachable; KeyError if the node is not in this version.
    fn distance_to(&self, node: &Bound<'_, PyAny>) -> PyResult<Option<u128>> {
        self.inner.distance_to(&check_id(node, "node")?).py()
    }

    /// One minimum-cost path [source, ..., node]; None if unreachable.
    fn path_to<'py>(
        &self,
        py: Python<'py>,
        node: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        match self.inner.path_to(&check_id(node, "node")?).py()? {
            Some(p) => Ok(Some(names_to_list(py, p)?)),
            None => Ok(None),
        }
    }

    /// Index for a descendant snapshot (or the same version). Incremental when every commit on
    /// the way only inserts or lowers costs, otherwise a full rebuild with a recorded reason.
    /// ValueError for ancestors, siblings, other lineages or a target without the source.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyPaths> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.detach(move || me.at(&snap)).py()?;
        Ok(PyPaths { inner })
    }

    /// Changed distances {node: (old, new)} versus another index with the same source and
    /// lineage (siblings allowed), for nodes present in both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyPaths>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.detach(move || a.diff(&b)).py()?;
        let d = PyDict::new(py);
        for (node, old, new) in changes {
            d.set_item(&*node, (old, new))?;
        }
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!(
            "Paths(source={:?}, version_id='{}', mode='{}')",
            &*self.inner.source(),
            self.inner.version_id(),
            self.inner.mode().as_str()
        )
    }
}

/// Immutable connected-components index of an undirected version (see connectivity()).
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
        d.set_item("unions", s.unions)?;
        d.set_item("find_steps", s.find_steps)?;
        d.set_item("copied_blocks", s.copied_blocks)?;
        Ok(d)
    }

    /// Whether u and v are connected (a node is connected to itself). KeyError if missing.
    fn connected(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner
            .connected(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// Index for a descendant snapshot (or the same version); same rules as Paths.at().
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyComponents> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.detach(move || me.at(&snap)).py()?;
        Ok(PyComponents { inner })
    }

    fn __repr__(&self) -> String {
        format!(
            "Components(version_id='{}', component_count={}, mode='{}')",
            self.inner.version_id(),
            self.inner.component_count(),
            self.inner.mode().as_str()
        )
    }
}

/// Net structural difference between two snapshots of one lineage (see diff()). All lists are
/// sorted by node IDs; undirected edges are reported with u <= v.
#[pyclass(name = "Diff", module = "chronograph", frozen)]
struct PyDiff {
    inner: core::GraphDiff,
}

#[pymethods]
impl PyDiff {
    /// Nodes present only in the new snapshot.
    #[getter]
    fn added_nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, self.inner.added_nodes.iter().map(|n| &**n))
    }

    /// Nodes present only in the old snapshot.
    #[getter]
    fn removed_nodes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, self.inner.removed_nodes.iter().map(|n| &**n))
    }

    /// (u, v, weight) edges present only in the new snapshot.
    #[getter]
    fn added_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(
            py,
            self.inner
                .added_edges
                .iter()
                .map(|(u, v, w)| (&**u, &**v, *w)),
        )
    }

    /// (u, v, weight) edges present only in the old snapshot.
    #[getter]
    fn removed_edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(
            py,
            self.inner
                .removed_edges
                .iter()
                .map(|(u, v, w)| (&**u, &**v, *w)),
        )
    }

    /// (u, v, old_weight, new_weight) for edges present in both with different weights.
    #[getter]
    fn weight_changes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(
            py,
            self.inner
                .weight_changes
                .iter()
                .map(|(u, v, a, b)| (&**u, &**v, *a, *b)),
        )
    }

    /// Whether both snapshots have identical logical content.
    #[getter]
    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn __len__(&self) -> usize {
        self.inner.len()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other
            .cast::<PyDiff>()
            .is_ok_and(|o| o.get().inner == self.inner)
    }

    fn __repr__(&self) -> String {
        let d = &self.inner;
        format!(
            "Diff(added_nodes={}, removed_nodes={}, added_edges={}, removed_edges={}, weight_changes={})",
            d.added_nodes.len(),
            d.removed_nodes.len(),
            d.added_edges.len(),
            d.removed_edges.len(),
            d.weight_changes.len()
        )
    }
}

/// Structural diff old -> new for two snapshots of the same lineage (any relation, including
/// siblings and reverse direction). ValueError for unrelated lineages.
#[pyfunction]
fn diff(
    py: Python<'_>,
    old: PyRef<'_, PySnapshot>,
    new: PyRef<'_, PySnapshot>,
) -> PyResult<PyDiff> {
    let (a, b) = (old.inner.clone(), new.inner.clone());
    let inner = py.detach(move || core::diff(&a, &b)).py()?;
    Ok(PyDiff { inner })
}

/// Breadth-first visit order from source (source first, neighbors in ID order).
#[pyfunction]
fn bfs<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let (snap, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let order = py.detach(move || core::bfs(&snap, &s)).py()?;
    names_to_list(py, order)
}

/// Depth-first preorder from source (iterative; neighbors in ID order).
#[pyfunction]
fn dfs<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let (snap, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let order = py.detach(move || core::dfs(&snap, &s)).py()?;
    names_to_list(py, order)
}

/// One minimum-cost path as a list ([source] if equal), None if target is unreachable.
#[pyfunction]
fn shortest_path<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let snap = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    match py.detach(move || core::shortest_path(&snap, &s, &t)).py()? {
        Some(p) => Ok(Some(names_to_list(py, p)?)),
        None => Ok(None),
    }
}

/// Builds a persistent single-source shortest-path index (Dijkstra, mode "build").
#[pyfunction]
fn sssp(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
) -> PyResult<PyPaths> {
    let (snap, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let inner = py.detach(move || core::sssp(&snap, &s)).py()?;
    Ok(PyPaths { inner })
}

/// Builds a connectivity index for an undirected snapshot (ValueError for directed graphs).
#[pyfunction]
fn connectivity(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<PyComponents> {
    let snap = snapshot.inner.clone();
    let inner = py.detach(move || core::connectivity(&snap)).py()?;
    Ok(PyComponents { inner })
}

/// Chronograph native extension: versioned graphs, structural and distance diffs, and persistent
/// incremental shortest-path and connectivity indexes. Import ``chronograph`` instead.
#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", core::VERSION)?;
    m.add_class::<PyGraph>()?;
    m.add_class::<PySnapshot>()?;
    m.add_class::<PyPaths>()?;
    m.add_class::<PyComponents>()?;
    m.add_class::<PyDiff>()?;
    m.add_function(wrap_pyfunction!(diff, m)?)?;
    m.add_function(wrap_pyfunction!(bfs, m)?)?;
    m.add_function(wrap_pyfunction!(dfs, m)?)?;
    m.add_function(wrap_pyfunction!(shortest_path, m)?)?;
    m.add_function(wrap_pyfunction!(sssp, m)?)?;
    m.add_function(wrap_pyfunction!(connectivity, m)?)?;
    Ok(())
}
