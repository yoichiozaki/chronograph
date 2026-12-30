//! The committed versions: ``Snapshot``.

use std::sync::OnceLock;

use chronograph_core as core;
use pyo3::buffer::PyBuffer;
use pyo3::exceptions::PyTypeError;
use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyIterator, PyList, PyMemoryView, PyString};

use crate::attrs::{attrs_to_dict, check_key, option_to_py};
use crate::cancel::{Compute, Objects, list};
use crate::{
    IntoPyResult, PyGraph, arg, attrs, check_id, edges_to_list, multi, names_to_list, py_bool,
    type_name,
};

/// One entry of `Snapshot.parallel_edge_history`.
type ParallelChange<'py> = (
    String,
    Option<(u64, Bound<'py, PyDict>)>,
    Option<(u64, Bound<'py, PyDict>)>,
);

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
            option_to_py(py, before, attrs::value_to_py)?,
            option_to_py(py, after, attrs::value_to_py)?,
        ))?;
    }
    Ok(out)
}

/// An immutable committed version. Only snapshots are algorithm inputs. A snapshot stays valid
/// after the workspace that produced it is gone. ``len(s)`` is the number of nodes, ``id in s``
/// tests membership and iterating yields node IDs in sorted order. Snapshots pickle through
/// ``to_bytes()``: the copy has the same content and message but starts a new lineage.
#[pyclass(name = "Snapshot", module = "chronograph", frozen, weakref)]
pub(crate) struct PySnapshot {
    pub(crate) inner: core::Snapshot,
    /// What the NetworkX backend has made of the version. It belongs to this object and not to the version, so that the
    /// garbage collector sees who has it.
    pub(crate) kept: OnceLock<Py<PyDict>>,
}

impl From<core::Snapshot> for PySnapshot {
    fn from(inner: core::Snapshot) -> Self {
        PySnapshot {
            inner,
            kept: OnceLock::new(),
        }
    }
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

    /// By this name, the functions of NetworkX that take a version find who runs them.
    #[classattr]
    #[pyo3(name = "__networkx_backend__")]
    const NETWORKX_BACKEND: &'static str = "chronograph";

    /// The same as ``directed``, by the name that the functions of NetworkX ask for.
    fn is_directed(&self) -> bool {
        self.inner.is_directed()
    }

    /// The same as ``multigraph``, by the name that the functions of NetworkX ask for.
    fn is_multigraph(&self) -> bool {
        self.inner.is_multigraph()
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(self.kept.get())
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
        Ok(parent.map(PySnapshot::from))
    }

    /// The version ``version_id`` of this history (this version or an ancestor) as a Snapshot,
    /// rebuilt by undoing the later commits (cost proportional to the changes undone).
    /// LineageError for a version of another lineage or one not on this history (a sibling);
    /// InvalidValueError for a malformed ID.
    fn ancestor(&self, py: Python<'_>, version_id: &str) -> PyResult<PySnapshot> {
        let id = version_id.parse::<core::VersionId>().py()?;
        let snap = self.inner.clone();
        let inner = py.compute(move || snap.ancestor(id)).py()?;
        Ok(PySnapshot::from(inner))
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
            .map(PySnapshot::from))
    }

    /// The same content as the root of a history of its own: a new version with this version's
    /// content, message and time but no parent, in O(1). A line of commits that never ends keeps
    /// the changes of every one of them; starting a new history now and then frees what came
    /// before, as soon as nothing else refers to it. Indexes of this version move to the new one
    /// and its descendants with ``at``; ``diff`` works across the cut, while ``merge``,
    /// ``rebase`` and ``common_ancestor`` find no common ancestor (LineageError).
    fn without_history(&self) -> PySnapshot {
        PySnapshot::from(self.inner.without_history())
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
    Ok(PySnapshot::from(inner))
}

/// A copy of the bytes of any bytes-like object (any object with the buffer protocol, whatever
/// its element format and shape, read in C order). TypeError for other objects; what a bytes-like
/// object raises comes out as it is.
pub(crate) fn buffer_bytes(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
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
pub(crate) fn _snapshot_from_bytes(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
) -> PyResult<PySnapshot> {
    snapshot_from_bytes(py, data)
}
