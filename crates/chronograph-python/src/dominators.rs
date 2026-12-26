//! Bindings of the incremental dominator tree: ``Dominators``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::{IntoPyResult, PySnapshot, cannot_pickle, changes_to_dict, check_id, parse_policy};

fn dominator_stats<'py>(py: Python<'py>, s: &core::DominatorStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("scanned_edges", s.scanned_edges)?;
    d.set_item("searched_insertions", s.searched_insertions)?;
    d.set_item("affected_nodes", s.affected_nodes)?;
    d.set_item("moved_nodes", s.moved_nodes)?;
    d.set_item("reached_nodes", s.reached_nodes)?;
    d.set_item("recomputed_regions", s.recomputed_regions)?;
    d.set_item("recomputed_nodes", s.recomputed_nodes)?;
    d.set_item("lost_nodes", s.lost_nodes)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// Immutable dominator-tree index of one version from one root (see dominators()).
#[pyclass(name = "Dominators", module = "chronograph", frozen, weakref)]
pub(crate) struct PyDominators {
    inner: core::Dominators,
}

#[pymethods]
impl PyDominators {
    /// Root node ID.
    #[getter]
    fn root(&self) -> String {
        self.inner.root().to_string()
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

    /// Number of nodes reachable from the root, the root included.
    #[getter]
    fn reachable_count(&self) -> usize {
        self.inner.reachable_count()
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
        dominator_stats(py, self.inner.stats())
    }

    /// Immediate dominator of ``node``: None for the root and for nodes unreachable from it.
    /// NodeNotFoundError if missing.
    fn idom(&self, node: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let found = self.inner.idom(&check_id(node, "node")?).py()?;
        Ok(found.map(|d| d.to_string()))
    }

    /// Whether ``a`` dominates ``b``: both are reachable from the root and every path from the
    /// root to ``b`` passes through ``a`` (a reachable node dominates itself). False if either is
    /// unreachable; NodeNotFoundError if either is missing. O(log depth).
    fn dominates(&self, a: &Bound<'_, PyAny>, b: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner
            .dominates(&check_id(a, "a")?, &check_id(b, "b")?)
            .py()
    }

    /// Whether ``node`` is reachable from the root. NodeNotFoundError if missing.
    fn is_reachable(&self, node: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner.is_reachable(&check_id(node, "node")?).py()
    }

    /// The dominator tree as {node: immediate dominator} for every reachable node except the
    /// root, in ID order: the result of dominator_tree() on this version.
    fn tree<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let me = self.inner.clone();
        let pairs = py.detach(move || me.tree());
        let d = PyDict::new(py);
        for (n, idom) in &pairs {
            d.set_item(&**n, &**idom)?;
        }
        Ok(d)
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyDominators> {
        Ok(PyDominators {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version). Insertions are incremental; with
    /// the "dynamic" policy removals are repaired too (the dominated subtrees they touch are
    /// recomputed). SourceMissingError if the root was removed.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyDominators> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.detach(move || me.at(&snap)).py()?;
        Ok(PyDominators { inner })
    }

    /// Changed immediate dominators {node: (old, new)} versus another index with the same root
    /// and lineage (siblings allowed), as answered by idom() (None: unreachable), for nodes
    /// present in both versions, sorted by node ID.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyDominators>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let changes = py.detach(move || a.diff(&b)).py()?;
        changes_to_dict(py, changes, |idom| idom.map(|d| d.to_string()))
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
            "Dominators(root={:?}, version_id='{}', reachable_count={}, policy='{}', mode='{}')",
            &*self.inner.root(),
            self.inner.version_id(),
            self.inner.reachable_count(),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// Builds an incremental dominator-tree index from ``root``: a node d dominates v when every
/// path from ``root`` to v passes through d. Arcs are followed in their direction (both ways
/// if undirected). NodeNotFoundError if ``root`` is missing. ``policy`` works as for sssp():
/// "conservative" handles insertions incrementally and rebuilds on removals, "dynamic"
/// recomputes only the dominated subtrees that removals touch.
#[pyfunction]
#[pyo3(signature = (snapshot, root, *, policy = "conservative"))]
pub(crate) fn dominators(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    root: &Bound<'_, PyAny>,
    policy: &str,
) -> PyResult<PyDominators> {
    let (snap, r) = (snapshot.inner.clone(), check_id(root, "root")?);
    let policy = parse_policy(policy)?;
    let inner = py
        .detach(move || core::Dominators::build_with(&snap, &r, policy))
        .py()?;
    Ok(PyDominators { inner })
}

/// Adds ``Dominators`` and ``dominators`` to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyDominators>()?;
    m.add_function(wrap_pyfunction!(dominators, m)?)?;
    Ok(())
}
