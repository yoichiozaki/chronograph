//! Bindings of the query functions: ``_execute`` (statements that change a workspace) and the
//! conversions it shares with ``_query``.

use std::collections::BTreeMap;

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyMapping, PyString, PyTuple};

use crate::attrs::{to_value, value_to_py_each};
use crate::cancel::Compute;
use crate::{PyGraph, exc, to_py_err, type_name};

/// Query parameters from a mapping of `str` names to attribute values (or None).
pub(crate) fn params(params: Option<&Bound<'_, PyAny>>) -> PyResult<BTreeMap<String, core::Value>> {
    let mut values = BTreeMap::new();
    let Some(params) = params else {
        return Ok(values);
    };
    let items = if let Ok(d) = params.cast::<PyDict>() {
        d.items()
    } else if let Ok(m) = params.cast::<PyMapping>() {
        m.items()?
    } else {
        return Err(PyTypeError::new_err(format!(
            "params must be a mapping of str names to values, not {}",
            type_name(params)
        )));
    };
    for item in items.iter() {
        let (k, v) = item.extract::<(Bound<'_, PyAny>, Bound<'_, PyAny>)>()?;
        let Ok(name) = k.cast::<PyString>() else {
            return Err(PyTypeError::new_err(format!(
                "parameter names must be str, not {}",
                type_name(&k)
            )));
        };
        values.insert(name.to_str()?.to_owned(), to_value(&v, 0)?);
    }
    Ok(values)
}

/// The Python exception for an error of a statement: a syntax error reports the character
/// position in ``text`` (the core reports a byte offset).
pub(crate) fn error(text: &str, e: core::Error) -> PyErr {
    match e {
        core::Error::QuerySyntax { message, position } => {
            let at = text[..position.min(text.len())].chars().count();
            exc::QuerySyntaxError::new_err((
                format!("query syntax error at position {at}: {message}"),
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
/// ``(columns, rows, counters)``. On any error the workspace is unchanged.
#[pyfunction]
#[pyo3(signature = (graph, text, params = None))]
fn _execute<'py>(
    py: Python<'py>,
    graph: PyRef<'_, PyGraph>,
    text: &str,
    params: Option<&Bound<'_, PyAny>>,
) -> PyResult<(Vec<String>, Bound<'py, PyList>, Bound<'py, PyDict>)> {
    let values = self::params(params)?;
    let owned = text.to_owned();
    let result = graph
        .taken(py, |g| {
            py.compute(move || core::execute(g, &owned, &values))
        })?
        .map_err(|e| error(text, e))?;
    let c = &result.counters;
    let counters = PyDict::new(py);
    counters.set_item("nodes_created", c.nodes_created)?;
    counters.set_item("nodes_deleted", c.nodes_deleted)?;
    counters.set_item("edges_created", c.edges_created)?;
    counters.set_item("edges_deleted", c.edges_deleted)?;
    counters.set_item("properties_set", c.properties_set)?;
    counters.set_item("labels_added", c.labels_added)?;
    counters.set_item("labels_removed", c.labels_removed)?;
    // The statement is done, so nothing stops the call any more.
    let rows = rows(py, &result.rows, &|| Ok(()))?;
    Ok((result.columns, rows, counters))
}

/// Adds ``_execute`` to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_execute, m)?)?;
    Ok(())
}
