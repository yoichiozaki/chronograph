//! Bindings of the connected-components index: ``Components``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::Compute;
use crate::{
    IntoPyResult, PySnapshot, changes_to_dict, check_id, groups_to_list, parse_policy, py_bool,
};

fn connectivity_stats<'py>(
    py: Python<'py>,
    s: &core::ConnectivityStats,
) -> PyResult<Bound<'py, PyDict>> {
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

/// Immutable connected-components index of one version (see connectivity()).
#[pyclass(name = "Components", module = "chronograph", frozen, weakref)]
pub(crate) struct PyComponents {
    inner: core::Components,
}

crate::incremental::index_methods! {
    PyComponents, connectivity_stats;

    /// The same index with another update policy for future at() calls. O(1).
    with_policy;

    /// Index for a descendant snapshot (or the same version); same rules as Paths.at(). Under the
    /// "dynamic" policy edge removals that keep their endpoints connected, and removals of
    /// isolated nodes, are incremental too.
    at;

    /// Number of connected components (isolated nodes count).
    #[getter]
    fn component_count(&self) -> usize {
        self.inner.component_count()
    }

    /// Whether arc orientation is ignored (weakly connected components).
    #[getter]
    fn weak(&self) -> bool {
        self.inner.options().weak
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

/// Builds a connectivity index. Directed graphs require ``weak=True`` (weakly connected
/// components; GraphKindError otherwise). ``policy`` works as for sssp().
#[pyfunction]
#[pyo3(signature = (snapshot, *, policy = "conservative", weak = false))]
pub(crate) fn connectivity(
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
