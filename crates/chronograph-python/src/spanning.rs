//! Bindings of the incremental minimum spanning forest: ``SpanningForest``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::{Compute, dict};
use crate::{IntoPyResult, PySnapshot, cannot_pickle, check_id, edges_to_list, parse_policy};

fn forest_stats<'py>(
    py: Python<'py>,
    s: &core::SpanningForestStats,
) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("tree_steps", s.tree_steps)?;
    d.set_item("inserted_edges", s.inserted_edges)?;
    d.set_item("removed_edges", s.removed_edges)?;
    d.set_item("swapped_edges", s.swapped_edges)?;
    d.set_item("reconnected_edges", s.reconnected_edges)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// Immutable minimum-spanning-forest index of one undirected version (see spanning_forest()).
#[pyclass(name = "SpanningForest", module = "chronograph", frozen, weakref)]
pub(crate) struct PySpanningForest {
    inner: core::SpanningForest,
}

#[pymethods]
impl PySpanningForest {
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

    /// Number of edges in the forest: nodes minus trees (connected components).
    #[getter]
    fn edge_count(&self) -> usize {
        self.inner.edge_count()
    }

    /// Sum of the forest's edge weights (an exact int; it can exceed 2**64 - 1).
    #[getter]
    fn total_weight(&self) -> u128 {
        self.inner.total_weight()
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
        forest_stats(py, self.inner.stats())
    }

    /// The forest's edges as (u, v, weight) with u <= v, sorted: exactly
    /// minimum_spanning_forest() of the version.
    fn edges<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        let edges = py.compute(move || me.edges())?;
        edges_to_list(py, &edges)
    }

    /// Whether the edge between u and v belongs to the forest (never for u == v).
    /// NodeNotFoundError if either node is missing.
    fn in_forest(&self, u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner
            .in_forest(&check_id(u, "u")?, &check_id(v, "v")?)
            .py()
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PySpanningForest> {
        Ok(PySpanningForest {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version). Insertions and cheaper edges are
    /// incremental; with the "dynamic" policy removals and more expensive edges are repaired
    /// too.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PySpanningForest> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PySpanningForest { inner })
    }

    /// The edges whose place in the forest differs versus another index of the lineage (siblings
    /// allowed), as {(u, v): (old, new)} with u <= v and the edge's weight in each forest (None:
    /// not in it), sorted by (u, v).
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PySpanningForest>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.compute(move || a.diff(&b)).py()?;
        let changes = changes.iter();
        dict(
            py,
            changes.map(|(u, v, old, new)| ((&**u, &**v), (*old, *new))),
        )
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
            "SpanningForest(version_id='{}', edge_count={}, total_weight={}, policy='{}', mode='{}')",
            self.inner.version_id(),
            self.inner.edge_count(),
            self.inner.total_weight(),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Builds an incremental minimum-spanning-forest index of an undirected graph; its edges()
/// equal minimum_spanning_forest(). GraphKindError for directed graphs. ``policy`` works as for
/// sssp().
#[pyfunction]
#[pyo3(signature = (snapshot, *, policy = "conservative"))]
pub(crate) fn spanning_forest(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    policy: &str,
) -> PyResult<PySpanningForest> {
    let (snap, policy) = (snapshot.inner.clone(), parse_policy(policy)?);
    let inner = py
        .compute(move || core::SpanningForest::build_with(&snap, policy))
        .py()?;
    Ok(PySpanningForest { inner })
}
