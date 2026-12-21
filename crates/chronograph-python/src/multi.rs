//! Conversions for multigraph parallel edges; the `Graph` and `Snapshot` methods that expose them
//! live with the other methods of those classes.

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::attrs::attrs_to_dict;
use crate::type_name;

/// A parallel edge key: any `str` (the empty string included).
pub(crate) fn key(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    match obj.cast::<PyString>() {
        Ok(s) => Ok(s.to_str()?.to_owned()),
        Err(_) => Err(PyTypeError::new_err(format!(
            "parallel edge keys must be str, not {}",
            type_name(obj)
        ))),
    }
}

/// `(u, v, key, weight)`, or with ``data`` `(u, v, key, weight, attrs)`.
pub(crate) fn edge_tuple<'py>(
    py: Python<'py>,
    e: &core::ParallelEdge,
    data: bool,
) -> PyResult<Bound<'py, PyTuple>> {
    let (u, v, key) = (&*e.u, &*e.v, &*e.key);
    if data {
        (u, v, key, e.weight, attrs_to_dict(py, &e.attrs)?).into_pyobject(py)
    } else {
        (u, v, key, e.weight).into_pyobject(py)
    }
}

pub(crate) fn edge_list<'py>(
    py: Python<'py>,
    edges: &[core::ParallelEdge],
    data: bool,
) -> PyResult<Bound<'py, PyList>> {
    let items = edges
        .iter()
        .map(|e| edge_tuple(py, e, data))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, items)
}

/// A parallel edge's state as `(weight, attrs)`, None while it does not exist.
pub(crate) fn state<'py>(
    py: Python<'py>,
    s: &core::ParallelState,
) -> PyResult<Option<(u64, Bound<'py, PyDict>)>> {
    s.as_ref()
        .map(|(w, attrs)| Ok((*w, attrs_to_dict(py, attrs)?)))
        .transpose()
}
