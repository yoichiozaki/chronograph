//! Bindings of the maximum-flow index: ``MaxFlow``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::Compute;
use crate::{
    IntoPyResult, PySnapshot, changes_to_dict, check_id, edges_to_list, names_to_list, parse_policy,
};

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
pub(crate) struct PyMaxFlow {
    inner: core::MaxFlow,
}

crate::incremental::index_methods! {
    PyMaxFlow, flow_stats;

    /// The same index with another update policy for future at() calls. O(1).
    with_policy;

    /// Index for a descendant snapshot (or the same version), continuing from the previous flow.
    /// Insertions and capacity increases are incremental; with the "dynamic" policy removals and
    /// capacity decreases are repaired too. SourceMissingError / SinkMissingError if a terminal
    /// was removed.
    at;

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

    /// Value of a maximum flow (an exact int; it can exceed 2**64 - 1).
    #[getter]
    fn value(&self) -> u128 {
        self.inner.value()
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

    /// The maximum flow that the index holds, as (tail, head, amount) for every edge with a net
    /// flow, in the direction of the flow, sorted. After at() it may be another maximum flow than
    /// a new index has; ``value`` and the cut are the same.
    fn flow<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let index = self.inner.clone();
        edges_to_list(py, &py.compute(move || index.flow())?)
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
pub(crate) fn max_flow(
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
