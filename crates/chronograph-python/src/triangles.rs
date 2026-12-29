//! Bindings of the triangle index: ``Triangles``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::cancel::{Compute, dict};
use crate::{IntoPyResult, PySnapshot, changes_to_dict, check_id, parse_policy};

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
pub(crate) struct PyTriangles {
    inner: core::Triangles,
}

crate::incremental::index_methods! {
    PyTriangles, triangle_stats;

    /// The same index with another update policy for future at() calls. O(1).
    with_policy;

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are too.
    at;

    /// Number of triangles in the version.
    #[getter]
    fn triangle_count(&self) -> u64 {
        self.inner.triangle_count()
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
pub(crate) fn triangles(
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
