//! Bindings of the query functions: ``_execute`` (statements that change a workspace) and the
//! conversions it shares with ``_query``.

use std::collections::BTreeMap;

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::PySnapshot;

use crate::attrs::{entries_of, to_value, value_to_py_each};
use crate::cancel::{Compute, Failure, Objects, program};
use crate::{PyGraph, exc, to_py_err, type_name};

/// Query parameters from a mapping of `str` names to attribute values (or None).
pub(crate) fn params(params: Option<&Bound<'_, PyAny>>) -> PyResult<BTreeMap<String, core::Value>> {
    let mut values = BTreeMap::new();
    let Some(params) = params else {
        return Ok(values);
    };
    let objects = Objects::default();
    let mut entries = entries_of(params, "params must be a mapping of str names to values")?;
    while let Some(entry) = objects.read(params.py(), &mut entries)? {
        let (k, v) = entry?;
        let Ok(name) = k.cast::<PyString>() else {
            return Err(PyTypeError::new_err(format!(
                "parameter names must be str, not {}",
                type_name(&k)
            )));
        };
        let name = name.to_str()?;
        if values
            .insert(name.to_owned(), to_value(&v, 0, &objects)?)
            .is_some()
        {
            return Err(exc::InvalidValueError::new_err(format!(
                "parameter {name:?} is bound twice"
            )));
        }
    }
    Ok(values)
}

/// The Python exception for an error of a statement.
pub(crate) fn error(text: &str, e: core::Error) -> PyErr {
    error_in("query", text, e)
}

/// The Python exception for an error of a text in ``language``: a syntax error reports the character
/// position in ``text`` (the core reports a byte offset).
pub(crate) fn error_in(language: &str, text: &str, e: core::Error) -> PyErr {
    match e {
        core::Error::QuerySyntax { message, position } => {
            let at = text[..position.min(text.len())].chars().count();
            exc::QuerySyntaxError::new_err((
                format!("{language} syntax error at position {at}: {message}"),
                at,
            ))
        }
        e => to_py_err(e),
    }
}

/// Result rows as a list of tuples. `each` is called for every object, and an error of it ends the
/// conversion.
pub(crate) fn rows<'py>(
    py: Python<'py>,
    rows: &[Vec<core::Value>],
    each: &dyn Fn() -> PyResult<()>,
) -> PyResult<Bound<'py, PyList>> {
    let out = PyList::empty(py);
    for row in rows {
        let items = row
            .iter()
            .map(|v| value_to_py_each(py, v, each))
            .collect::<PyResult<Vec<_>>>()?;
        out.append(PyTuple::new(py, items)?)?;
    }
    Ok(out)
}

/// Runs a statement on the workspace ``graph`` (see ``chronograph.execute``) and returns
/// ``result(columns, rows, counters)``. On any error, one of ``result`` included, the workspace is
/// unchanged. ``max_rows`` bounds the rows of each step.
#[pyfunction]
#[pyo3(signature = (graph, text, params, result, max_rows = None))]
fn _execute(
    py: Python<'_>,
    graph: PyRef<'_, PyGraph>,
    text: &str,
    params: Option<&Bound<'_, PyAny>>,
    result: Py<PyAny>,
    #[pyo3(from_py_with = crate::arg::max_rows)] max_rows: Option<u64>,
) -> PyResult<Py<PyAny>> {
    let values = self::params(params)?;
    let options = core::QueryOptions { max_rows };
    let owned = text.to_owned();
    // The changes are the last step, so whatever stops the call has come before them.
    let prepare = |done: core::ExecuteResult| {
        program(|py| {
            let c = &done.counters;
            let counters = PyDict::new(py);
            counters.set_item("nodes_created", c.nodes_created)?;
            counters.set_item("nodes_deleted", c.nodes_deleted)?;
            counters.set_item("edges_created", c.edges_created)?;
            counters.set_item("edges_deleted", c.edges_deleted)?;
            counters.set_item("properties_set", c.properties_set)?;
            counters.set_item("labels_added", c.labels_added)?;
            counters.set_item("labels_removed", c.labels_removed)?;
            let objects = Objects::default();
            let rows = rows(py, &done.rows, &|| objects.next(py))?;
            result.call1(py, (done.columns, rows, counters))
        })
    };
    let done = graph.taken(py, |g| {
        py.compute(move || core::query::execute_after_with(g, &owned, &values, &options, prepare))
    })?;
    done.map_err(|e| match e {
        Failure::Core(e) => error(text, e),
        Failure::Python(e) => e,
    })
}

/// ``(steps, maintained, reason)`` of a plan, each step as the arguments of
/// ``chronograph.PlanStep``, and the text of the plan.
pub(crate) type Plan<'py> = (Bound<'py, PyTuple>, bool, Option<String>, String);

pub(crate) fn plan<'py>(py: Python<'py>, plan: &core::QueryPlan) -> PyResult<Plan<'py>> {
    let steps = steps(py, &plan.steps)?;
    Ok((
        steps,
        plan.maintained,
        plan.reason.clone(),
        plan.to_string(),
    ))
}

fn steps<'py>(py: Python<'py>, from: &[core::PlanStep]) -> PyResult<Bound<'py, PyTuple>> {
    let step = |step: &core::PlanStep| {
        (
            step.kind,
            &step.part,
            PyTuple::new(py, &step.binds)?,
            step.access,
            &step.lookup,
            step.estimate,
            step.rows,
            step.tried,
            steps(py, &step.steps)?,
        )
            .into_pyobject(py)
    };
    PyTuple::new(py, from.iter().map(step).collect::<PyResult<Vec<_>>>()?)
}

/// The plan of a query (see ``chronograph.explain``). ``run`` counts what its steps do.
#[pyfunction]
#[pyo3(signature = (snapshot, text, params = None, run = false, max_rows = None))]
fn _explain<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    params: Option<&Bound<'_, PyAny>>,
    run: bool,
    #[pyo3(from_py_with = crate::arg::max_rows)] max_rows: Option<u64>,
) -> PyResult<Plan<'py>> {
    let values = self::params(params)?;
    let options = core::query::ExplainOptions { run, max_rows };
    let (snap, owned) = (snapshot.inner.clone(), text.to_owned());
    let found = py
        .compute(move || core::query::explain_with(&snap, &owned, &values, &options))?
        .map_err(|e| error(text, e))?;
    plan(py, &found)
}

/// Adds ``_execute`` and ``_explain`` to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_execute, m)?)?;
    m.add_function(wrap_pyfunction!(_explain, m)?)?;
    Ok(())
}
