//! Bindings of the shortest-path index: ``Paths``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::{Compute, dict};
use crate::{
    IntoPyResult, PySnapshot, changes_to_dict, check_id, names_to_list, parse_direction,
    parse_policy,
};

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
pub(crate) struct PyPaths {
    inner: core::ShortestPaths,
}

crate::incremental::index_methods! {
    PyPaths, sssp_stats;

    /// The same index (same labels, version and stats) with another update policy for future
    /// at() calls. O(1).
    with_policy;

    /// Index for a descendant snapshot (or the same version). Under the "conservative" policy
    /// the update is incremental when every commit on the way only inserts or lowers costs and a
    /// full rebuild with a recorded reason otherwise; the "dynamic" policy also repairs removals
    /// and weight increases incrementally. LineageError for ancestors, siblings or other
    /// lineages; SourceMissingError if the target lacks the root.
    at;

    /// Root node ID: the source, or with direction "reverse" the target of every path.
    #[getter]
    fn source(&self) -> String {
        self.inner.source().to_string()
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

/// Builds a persistent shortest-path index (Dijkstra, mode "build"). ``policy`` selects which
/// changes later at() calls repair incrementally ("conservative": insertions and cost decreases;
/// "dynamic": removals and cost increases too). ``direction="reverse"`` indexes distances *to*
/// ``source`` instead of from it.
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, policy = "conservative", direction = "forward"))]
pub(crate) fn sssp(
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
