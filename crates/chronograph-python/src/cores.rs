//! Bindings of the core-number index: ``CoreNumbers``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::{Compute, dict};
use crate::{
    IntoPyResult, PySnapshot, arg, changes_to_dict, check_id, names_to_list, parse_policy,
};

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
pub(crate) struct PyCoreNumbers {
    inner: core::CoreNumbers,
}

crate::incremental::index_methods! {
    PyCoreNumbers, core_stats;

    /// The same index with another update policy for future at() calls.
    with_policy;

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are too.
    at;

    /// The largest core number (degeneracy); 0 without edges.
    #[getter]
    fn degeneracy(&self) -> u32 {
        self.inner.degeneracy()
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
pub(crate) fn core_numbers(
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
