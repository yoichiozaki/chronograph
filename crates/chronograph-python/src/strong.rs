//! Bindings of the strong-components index: ``StrongComponents``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::Compute;
use crate::{
    IntoPyResult, PySnapshot, changes_to_dict, check_id, groups_to_list, parse_policy, py_bool,
};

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
pub(crate) struct PyStrongComponents {
    inner: core::StrongComponents,
}

crate::incremental::index_methods! {
    PyStrongComponents, strong_stats;

    /// The same index with another update policy for future at() calls. O(1).
    with_policy;

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are repaired too (removals inside a component are bypassed
    /// or the component is recomputed locally).
    at;

    /// Number of strongly connected components.
    #[getter]
    fn component_count(&self) -> usize {
        self.inner.component_count()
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
pub(crate) fn strong_components(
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
