//! The persistent part of `chronograph.sparql.StandingQuery`.

use chronograph_core::VersionId;
use chronograph_core::sparql::{self, QueryChanges, QueryOptions, QueryResult, StandingQuery};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use super::{bindings, node_rows, solution_rows};
use crate::cancel::Compute;
use crate::standing::{History, history};
use crate::{IntoPyResult, PySnapshot, arg, cannot_pickle, parse_policy, query::error, to_py_err};

type Changes<'py> = (String, Bound<'py, PyList>, Bound<'py, PyList>);

fn changes<'py>(py: Python<'py>, c: &QueryChanges) -> PyResult<Changes<'py>> {
    Ok((
        c.version_id.to_string(),
        solution_rows(py, &c.added)?,
        solution_rows(py, &c.removed)?,
    ))
}

/// A standing SPARQL query for one snapshot.
#[pyclass(
    name = "_StandingSparql",
    module = "chronograph._native",
    frozen,
    weakref
)]
struct Standing {
    inner: StandingQuery,
}

#[pymethods]
impl Standing {
    /// An optional ASK answer and the rows of a SELECT result.
    fn result<'py>(&self, py: Python<'py>) -> PyResult<(Option<bool>, Bound<'py, PyList>)> {
        let me = self.inner.clone();
        match py.compute(move || me.result())? {
            QueryResult::Solutions(sol) => Ok((None, solution_rows(py, &sol)?)),
            QueryResult::Boolean(b) => Ok((Some(b), PyList::empty(py))),
            QueryResult::Graph(_) => unreachable!("standing queries return SELECT or ASK"),
        }
    }

    /// Projected variables, without their question marks.
    #[getter]
    fn variables(&self) -> Vec<String> {
        self.inner.variables()
    }

    /// The number of result rows.
    #[getter]
    fn row_count(&self) -> usize {
        self.inner.row_count()
    }

    /// Original query text.
    #[getter]
    fn text(&self) -> &str {
        self.inner.text()
    }

    /// Initial bindings as RDF node IDs.
    #[getter]
    fn params<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (name, term) in &self.inner.options().bindings {
            d.set_item(name, term.to_node_id())?;
        }
        Ok(d)
    }

    /// Whether the index has an incremental plan.
    #[getter]
    fn maintained(&self) -> bool {
        self.inner.is_maintained()
    }

    /// How this version was obtained.
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Policy for the next update.
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Counters for this version.
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let s = self.inner.stats();
        let d = PyDict::new(py);
        d.set_item("mode", s.mode.as_str())?;
        d.set_item("reason", s.reason.as_deref())?;
        d.set_item("version_steps", s.version_steps)?;
        d.set_item("changed_triples", s.changed_triples)?;
        d.set_item("scanned_triples", s.scanned_triples)?;
        d.set_item("compared_rows", s.compared_rows)?;
        d.set_item("delta_rows", s.delta_rows)?;
        d.set_item("affected_groups", s.affected_groups)?;
        d.set_item("group_rows", s.group_rows)?;
        d.set_item("replanned", s.replanned)?;
        d.set_item("added_rows", s.added_rows)?;
        d.set_item("removed_rows", s.removed_rows)?;
        d.set_item("work", s.work)?;
        d.set_item("copied_blocks", s.copied_blocks)?;
        Ok(d)
    }

    /// The indexed version.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The indexed snapshot.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot().clone(),
        }
    }

    /// Move to a descendant.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<Self> {
        let (me, snapshot) = (self.inner.clone(), target.inner.clone());
        py.compute(move || me.at(&snapshot))?
            .map(|inner| Self { inner })
            .map_err(|e| error(self.inner.text(), e))
    }

    /// The other version's ID, added rows and removed rows.
    fn changes<'py>(&self, py: Python<'py>, other: PyRef<'_, Self>) -> PyResult<Changes<'py>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let c = py.compute(move || a.changes(&b))?.map_err(to_py_err)?;
        changes(py, &c)
    }

    /// One change feed per version, in order.
    fn timeline<'py>(
        &self,
        py: Python<'py>,
        versions: Vec<PyRef<'_, PySnapshot>>,
    ) -> PyResult<Vec<Changes<'py>>> {
        let me = self.inner.clone();
        let snapshots: Vec<_> = versions.iter().map(|s| s.inner.clone()).collect();
        let line = py
            .compute(move || me.timeline(&snapshots))?
            .map_err(|e| error(self.inner.text(), e))?;
        line.iter().map(|c| changes(py, c)).collect()
    }

    /// Change the policy without evaluating anything.
    fn with_policy(&self, policy: &str) -> PyResult<Self> {
        Ok(Self {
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

/// Evaluate a standing SELECT or ASK on a snapshot.
#[pyfunction]
#[pyo3(signature = (snapshot, text, params, base, now, seed, max_solutions, policy))]
#[allow(clippy::too_many_arguments)]
fn _standing_sparql(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    params: Vec<(String, String)>,
    base: Option<String>,
    now: Option<String>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
    policy: &str,
) -> PyResult<Standing> {
    let options = QueryOptions {
        base,
        bindings: bindings(params)?,
        now,
        seed,
        max_solutions,
        service: None,
    };
    let policy = parse_policy(policy)?;
    let (s, owned) = (snapshot.inner.clone(), text.to_owned());
    py.compute(move || StandingQuery::build_with(&s, &owned, &options, policy))?
        .map(|inner| Standing { inner })
        .map_err(|e| error(text, e))
}

/// The solutions that a query has had along a history (see ``chronograph.sparql.query_history``).
#[pyfunction]
#[pyo3(signature = (snapshot, text, params, since, base, now, seed, max_solutions))]
#[allow(clippy::too_many_arguments)]
fn _sparql_query_history<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    params: Vec<(String, String)>,
    since: Option<&str>,
    base: Option<String>,
    now: Option<String>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<History<'py>> {
    let options = QueryOptions {
        base,
        bindings: bindings(params)?,
        now,
        seed,
        max_solutions,
        service: None,
    };
    let since = since.map(str::parse::<VersionId>).transpose().py()?;
    let (s, owned) = (snapshot.inner.clone(), text.to_owned());
    let found = py
        .compute(move || sparql::query_history(&s, &owned, &options, since))?
        .map_err(|e| error(text, e))?;
    history(py, found, |rows| node_rows(py, rows))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Standing>()?;
    m.add_function(wrap_pyfunction!(_sparql_query_history, m)?)?;
    m.add_function(wrap_pyfunction!(_standing_sparql, m)?)?;
    Ok(())
}
