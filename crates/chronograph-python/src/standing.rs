//! Bindings of standing queries: ``_StandingQuery``, ``_standing_query`` and ``_query_history``, wrapped
//! by ``chronograph._standing``.

use chronograph_core as core;
use core::query::{HistoryStats, QueryChanges, StandingOptions, StandingQuery, StandingStats};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::attrs::value_to_py;
use crate::cancel::{Compute, Objects};
use crate::{IntoPyResult, PySnapshot, cannot_pickle, parse_policy, query};

pub(crate) fn snapshots(versions: &Bound<'_, PyAny>) -> PyResult<Vec<core::Snapshot>> {
    crate::cancel::sequence(versions, "an ordered iterable of snapshots")?
        .map(|s| Ok(s?.extract::<PyRef<'_, PySnapshot>>()?.inner.clone()))
        .collect()
}

fn stats<'py>(py: Python<'py>, s: &StandingStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_nodes", s.changed_nodes)?;
    d.set_item("changed_edges", s.changed_edges)?;
    d.set_item("seeds", s.seeds)?;
    d.set_item("delta_rows", s.delta_rows)?;
    d.set_item("added_rows", s.added_rows)?;
    d.set_item("removed_rows", s.removed_rows)?;
    d.set_item("affected_groups", s.affected_groups)?;
    d.set_item("work", s.work)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// ``(version_id, added rows, removed rows)``.
type Changes<'py> = (String, Bound<'py, PyList>, Bound<'py, PyList>);

fn changes<'py>(py: Python<'py>, c: &QueryChanges) -> PyResult<Changes<'py>> {
    let objects = Objects::default();
    let rows = |rows| query::rows(py, rows, &|| objects.next(py));
    Ok((c.version_id.to_string(), rows(&c.added)?, rows(&c.removed)?))
}

/// A query maintained across versions (wrapped by ``chronograph.StandingQuery``).
#[pyclass(
    name = "_StandingQuery",
    module = "chronograph._native",
    frozen,
    weakref
)]
pub(crate) struct PyStandingQuery {
    inner: StandingQuery,
}

#[pymethods]
impl PyStandingQuery {
    /// Column names.
    #[getter]
    fn columns(&self) -> Vec<String> {
        self.inner.columns().to_vec()
    }

    /// ``(rows, immutable)``: the rows of the result as new tuples, and whether nobody can change
    /// them because no value is a list or a dict.
    fn rows<'py>(&self, py: Python<'py>) -> PyResult<(Bound<'py, PyList>, bool)> {
        let me = self.inner.clone();
        let result = py.compute(move || me.result())?;
        let containers = result
            .rows
            .iter()
            .flatten()
            .any(|v| matches!(v, core::Value::List(_) | core::Value::Map(_)));
        let objects = Objects::default();
        let rows = query::rows(py, &result.rows, &|| objects.next(py))?;
        Ok((rows, !containers))
    }

    /// Number of rows of the result.
    #[getter]
    fn row_count(&self) -> usize {
        self.inner.row_count()
    }

    /// The query's text.
    #[getter]
    fn text(&self) -> String {
        self.inner.text().to_string()
    }

    /// The query's parameters.
    #[getter]
    fn params<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (k, v) in self.inner.params() {
            d.set_item(k, value_to_py(py, v)?)?;
        }
        Ok(d)
    }

    /// Whether at() maintains the result incrementally.
    #[getter]
    fn maintained(&self) -> bool {
        self.inner.is_maintained()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Work counters of the operation that produced this version (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        stats(py, self.inner.stats())
    }

    /// Version this standing query describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this standing query describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot::from(self.inner.snapshot().clone())
    }

    /// The standing query for a descendant snapshot (or the same version).
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyStandingQuery> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        py.compute(move || me.at(&snap))?
            .map(|inner| PyStandingQuery { inner })
            .map_err(|e| query::error(self.inner.text(), e))
    }

    /// ``(version_id, added, removed)`` from this version to ``other``.
    fn changes<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyStandingQuery>,
    ) -> PyResult<Changes<'py>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let c = py
            .compute(move || a.changes(&b))?
            .map_err(crate::to_py_err)?;
        changes(py, &c)
    }

    /// ``[(version_id, added, removed), ...]`` along ``versions``.
    fn timeline<'py>(
        &self,
        py: Python<'py>,
        versions: Vec<PyRef<'_, PySnapshot>>,
    ) -> PyResult<Vec<Changes<'py>>> {
        let me = self.inner.clone();
        let snaps: Vec<core::Snapshot> = versions.iter().map(|s| s.inner.clone()).collect();
        let line = py
            .compute(move || me.timeline(&snaps))?
            .map_err(|e| query::error(self.inner.text(), e))?;
        line.iter().map(|c| changes(py, c)).collect()
    }

    /// The same standing query with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyStandingQuery> {
        Ok(PyStandingQuery {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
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
}

/// Evaluates a query on a snapshot as a standing query (see ``chronograph.standing_query``).
/// ``max_rows`` applies on every version as in ``chronograph.query``.
#[pyfunction]
#[pyo3(signature = (snapshot, text, params = None, policy = "conservative", max_rows = None))]
fn _standing_query(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    params: Option<&Bound<'_, PyAny>>,
    policy: &str,
    #[pyo3(from_py_with = crate::arg::max_rows)] max_rows: Option<u64>,
) -> PyResult<PyStandingQuery> {
    let values = query::params(params)?;
    let options = StandingOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_max_rows(max_rows);
    let (snap, owned) = (snapshot.inner.clone(), text.to_owned());
    py.compute(move || StandingQuery::build_with(&snap, &owned, &values, options))?
        .map(|inner| PyStandingQuery { inner })
        .map_err(|e| query::error(text, e))
}

fn history_stats<'py>(py: Python<'py>, s: &HistoryStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("versions", s.versions)?;
    d.set_item("incremental", s.incremental)?;
    d.set_item("evaluated", s.evaluated)?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("work", s.work)?;
    Ok(d)
}

/// ``(since, until, since_time, until_time)``.
type Span = (String, Option<String>, Option<i64>, Option<i64>);

/// ``(columns, rows, spans, stats)``.
pub(crate) type History<'py> = (
    Vec<String>,
    Bound<'py, PyList>,
    Vec<Span>,
    Bound<'py, PyDict>,
);

/// The parts of a history, whose rows ``rows`` makes objects of.
pub(crate) fn history<'py, R>(
    py: Python<'py>,
    found: core::QueryHistory<R>,
    rows: impl FnOnce(&[R]) -> PyResult<Bound<'py, PyList>>,
) -> PyResult<History<'py>> {
    let spans = found.spans.into_iter();
    let (values, spans): (Vec<R>, Vec<Span>) = spans
        .map(|s| {
            let (since, until) = (s.since.to_string(), s.until.map(|v| v.to_string()));
            (s.row, (since, until, s.since_time, s.until_time))
        })
        .unzip();
    let stats = history_stats(py, &found.stats)?;
    Ok((found.columns, rows(&values)?, spans, stats))
}

/// ``(columns, rows, spans, stats)``: the rows that a query has had along a history, and the versions
/// of each (see ``chronograph.query_history``).
/// ``max_rows`` applies separately to each version.
#[pyfunction]
#[pyo3(signature = (snapshot, text, params = None, since = None, max_rows = None))]
fn _query_history<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    params: Option<&Bound<'_, PyAny>>,
    since: Option<&str>,
    #[pyo3(from_py_with = crate::arg::max_rows)] max_rows: Option<u64>,
) -> PyResult<History<'py>> {
    let values = query::params(params)?;
    let options = core::QueryOptions { max_rows };
    let since = since.map(str::parse::<core::VersionId>).transpose().py()?;
    let (snap, owned) = (snapshot.inner.clone(), text.to_owned());
    let found = py
        .compute(move || core::query_history_with(&snap, &owned, &values, since, &options))?
        .map_err(|e| query::error(text, e))?;
    let objects = Objects::default();
    history(py, found, |rows| {
        query::rows(py, rows, &|| objects.next(py))
    })
}

/// Adds ``_StandingQuery``, ``_standing_query`` and ``_query_history`` to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyStandingQuery>()?;
    m.add_function(wrap_pyfunction!(_standing_query, m)?)?;
    m.add_function(wrap_pyfunction!(_query_history, m)?)?;
    Ok(())
}
