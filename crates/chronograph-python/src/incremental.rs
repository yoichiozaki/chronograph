//! Shared index methods and the bindings of ``PageRankIndex`` and ``LocalIndex``.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::pyclass::{PyTraverseError, PyVisit};
use pyo3::types::PyDict;

use crate::attrs::{to_value, value_to_py};
use crate::cancel::{Compute, Failure, Objects, dict, program};
use crate::{IntoPyResult, PySnapshot, arg, cannot_pickle, check_id, exc, to_py_err};

/// PyO3 needs to see all the methods together, after expansion. Each index supplies its own
/// counters, the descriptions of its updates, and the methods specific to its answers.
macro_rules! index_methods {
    ($index:ident, $stats:ident;
        $(#[$policy_doc:meta])+ with_policy;
        $(#[$at_doc:meta])+ at;
        $($method:item)*
    ) => {
        #[pymethods]
        impl $index {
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

            /// Update policy used by at(): "conservative" or "dynamic".
            #[getter]
            fn policy(&self) -> &'static str {
                self.inner.policy().as_str()
            }

            /// Work counters of the operation that produced this index (a new dict on every access).
            #[getter]
            fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
                $stats(py, self.inner.stats())
            }

            $(#[$policy_doc])+
            fn with_policy(&self, policy: &str) -> PyResult<Self> {
                Ok(Self {
                    inner: self.inner.with_policy($crate::parse_policy(policy)?),
                })
            }

            $(#[$at_doc])+
            fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<Self> {
                let (me, snap) = (self.inner.clone(), target.inner.clone());
                let inner = py.compute(move || me.at(&snap)).py()?;
                Ok(Self { inner })
            }

            fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
                Err($crate::cannot_pickle(slf))
            }

            fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
                slf
            }

            fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
                slf
            }

            $($method)*
        }
    };
}

pub(crate) use index_methods;

/// Dynamic PageRank of one version (see ``pagerank_index``). Immutable; ``at(target)`` returns
/// the index of another version of the lineage, updated incrementally.
#[pyclass(name = "PageRankIndex", module = "chronograph", frozen)]
pub(crate) struct PyPageRankIndex {
    inner: core::PageRankIndex,
}

#[pymethods]
impl PyPageRankIndex {
    /// The index for ``target``, any version of the same lineage (LineageError otherwise).
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<Self> {
        let (index, target) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || index.at(&target)).py()?;
        Ok(PyPageRankIndex { inner })
    }

    /// The score of ``node`` (NodeNotFoundError if it is absent).
    fn score(&self, node: &Bound<'_, PyAny>) -> PyResult<f64> {
        let node = check_id(node, "node")?;
        self.inner
            .score(&node)
            .ok_or_else(|| to_py_err(core::Error::NodeNotFound(node)))
    }

    /// ``{node: score}`` for every node, in ID order.
    fn scores<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let scores = py.compute(|| self.inner.scores())?;
        dict(py, scores.iter().map(|(id, x)| (&**id, *x)))
    }

    /// Guaranteed bound on the L1 distance of the scores from the exact PageRank, at most
    /// ``tolerance``; it covers the rounding errors of the computation.
    #[getter]
    fn error_bound(&self) -> f64 {
        self.inner.error_bound()
    }

    /// The damping factor.
    #[getter]
    fn damping(&self) -> f64 {
        self.inner.damping()
    }

    /// The L1 error bound the index maintains.
    #[getter]
    fn tolerance(&self) -> f64 {
        self.inner.tolerance()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// ``{"mode", "reason", "touched_nodes", "pushes", "cleanup"}`` of the last build or update.
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let s = self.inner.stats();
        let out = PyDict::new(py);
        out.set_item("mode", self.inner.mode().as_str())?;
        out.set_item("reason", s.reason.as_deref())?;
        out.set_item("touched_nodes", s.touched_nodes)?;
        out.set_item("pushes", s.pushes)?;
        out.set_item("cleanup", s.cleanup)?;
        Ok(out)
    }

    /// The version the scores describe.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.snapshot().version_id().to_string()
    }

    /// The snapshot the scores describe.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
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
            "PageRankIndex(version_id='{}', mode={:?}, error_bound={:e})",
            self.inner.snapshot().version_id(),
            self.inner.mode().as_str(),
            self.inner.error_bound()
        )
    }
}

/// PageRank of ``snapshot`` (as ``pagerank``: uniform teleport, dangling nodes spread evenly,
/// weights ignored) as an index whose ``at(target)`` updates the scores incrementally by
/// residual push, keeping the L1 distance from the exact scores within ``tolerance``.
/// InvalidValueError unless ``0 <= damping < 1`` and ``tolerance > 0``; ConvergenceError when a
/// damping factor very close to 1 makes the tolerance unattainable in reasonable work.
#[pyfunction]
#[pyo3(signature = (snapshot, *, damping = 0.85, tolerance = 1e-6))]
pub(crate) fn pagerank_index(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::damping)] damping: f64,
    #[pyo3(from_py_with = arg::tolerance)] tolerance: f64,
) -> PyResult<PyPageRankIndex> {
    let snap = snapshot.inner.clone();
    let inner = py
        .compute(move || core::PageRankIndex::build(&snap, damping, tolerance))
        .py()?;
    Ok(PyPageRankIndex { inner })
}

/// Calls ``function(snapshot, node)`` and converts the result to an attribute value (or `Null`
/// for None), nested at most as deep as an attribute value may be (InvalidValueError).
fn call(
    function: &Py<PyAny>,
    snapshot: &Py<PySnapshot>,
    node: &str,
) -> Result<core::Value, Failure> {
    program(|py| {
        let out = function.bind(py).call1((snapshot.clone_ref(py), node))?;
        let value = to_value(&out, 0, &Objects::default())?;
        if value.depth() > core::MAX_VALUE_DEPTH {
            return Err(exc::InvalidValueError::new_err((format!(
                "invalid argument: attribute values may nest at most {} levels deep",
                core::MAX_VALUE_DEPTH
            ),)));
        }
        Ok(value)
    })
}

/// One value per node of a local function, maintained along versions (see ``local_index``).
#[pyclass(name = "LocalIndex", module = "chronograph", frozen)]
pub(crate) struct PyLocalIndex {
    inner: core::LocalIndex,
    function: Py<PyAny>,
}

#[pymethods]
impl PyLocalIndex {
    /// The index for ``target`` (any version of the same lineage): the function is called again
    /// only for the nodes within ``radius`` hops of a change.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<Self> {
        let view = Py::new(
            py,
            PySnapshot {
                inner: target.inner.clone(),
            },
        )?;
        let value = |_: &core::Snapshot, node: &str| call(&self.function, &view, node);
        let inner = py.compute_attached(|| self.inner.at(&target.inner, value))??;
        Ok(PyLocalIndex {
            inner,
            function: self.function.clone_ref(py),
        })
    }

    /// Changed values {node: (old, new)} versus another index of the lineage (siblings allowed),
    /// for nodes present in both versions, sorted by node ID. The indexes should hold the values
    /// of one function, which is not checked.
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyLocalIndex>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let (d, objects) = (PyDict::new(py), Objects::default());
        for (node, old, new) in py.compute(move || a.diff(&b)).py()? {
            objects.next(py)?;
            d.set_item(&*node, (value_to_py(py, &old)?, value_to_py(py, &new)?))?;
        }
        Ok(d)
    }

    /// The value of ``node`` (NodeNotFoundError if it is absent).
    fn value<'py>(&self, py: Python<'py>, node: &Bound<'_, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let node = check_id(node, "node")?;
        match self.inner.value(&node) {
            Some(v) => value_to_py(py, &v),
            None => Err(exc::NodeNotFoundError::new_err((node,))),
        }
    }

    /// ``{node: value}`` for every node, in ID order.
    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let (out, objects) = (PyDict::new(py), Objects::default());
        for (id, v) in py.compute(|| self.inner.values())? {
            objects.next(py)?;
            out.set_item(&*id, value_to_py(py, &v)?)?;
        }
        Ok(out)
    }

    /// The radius the function depends on.
    #[getter]
    fn radius(&self) -> usize {
        self.inner.radius()
    }

    /// The function.
    #[getter]
    fn function(&self, py: Python<'_>) -> Py<PyAny> {
        self.function.clone_ref(py)
    }

    /// "build" or "incremental".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// ``{"mode", "seeds", "recomputed", "removed"}`` of the last build or update.
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let s = self.inner.stats();
        let out = PyDict::new(py);
        out.set_item("mode", self.inner.mode().as_str())?;
        out.set_item("seeds", s.seeds)?;
        out.set_item("recomputed", s.recomputed)?;
        out.set_item("removed", s.removed)?;
        Ok(out)
    }

    /// The version the values describe.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.snapshot().version_id().to_string()
    }

    /// The snapshot the values describe.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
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

    /// Shows the callback to the cycle collector: a callback that refers back to its index (a
    /// bound method of the index's owner, for example) forms a cycle that the collector can
    /// only reclaim if it sees this reference. The index stays immutable: the cycle is broken
    /// through the other objects in it.
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.function)
    }

    fn __repr__(&self) -> String {
        format!(
            "LocalIndex(version_id='{}', radius={}, mode={:?})",
            self.inner.snapshot().version_id(),
            self.inner.radius(),
            self.inner.mode().as_str()
        )
    }
}

/// ``function(snapshot, node)`` for every node of ``snapshot``, as an index whose
/// ``at(target)`` calls the function again only for the nodes within ``radius`` hops of a change
/// (in either version, ignoring direction) and shares every other value. The function must
/// depend only on the graph within ``radius`` hops of the node (nodes, edges, weights and
/// attributes) and return an attribute value (or None); its exceptions propagate. TypeError if
/// ``function`` is not callable (also for an empty snapshot, where it is not called yet);
/// LimitExceededError for a ``radius`` outside ``0..=2**64 - 1`` (the native size range).
#[pyfunction]
#[pyo3(signature = (snapshot, function, *, radius = 1))]
pub(crate) fn local_index(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    function: Py<PyAny>,
    #[pyo3(from_py_with = arg::radius)] radius: usize,
) -> PyResult<PyLocalIndex> {
    if !function.bind(py).is_callable() {
        return Err(pyo3::exceptions::PyTypeError::new_err(format!(
            "function must be callable, not {}",
            crate::type_name(function.bind(py))
        )));
    }
    let view = Py::new(
        py,
        PySnapshot {
            inner: snapshot.inner.clone(),
        },
    )?;
    let value = |_: &core::Snapshot, node: &str| call(&function, &view, node);
    let inner =
        py.compute_attached(|| core::LocalIndex::build(&snapshot.inner, radius, value))??;
    Ok(PyLocalIndex { inner, function })
}
