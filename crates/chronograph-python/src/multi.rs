//! Conversions for multigraph parallel edges; the `Graph` and `Snapshot` methods that expose them
//! live with the other methods of those classes.

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::attrs::{attrs_to_dict, extract_attrs};
use crate::cancel::Objects;
use crate::{check_arities, check_id, check_weight, type_name};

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

/// A parallel edge of a batch: `(u, v, key, weight, attributes)`, without a key for an automatic
/// one.
pub(crate) type Item = (
    String,
    String,
    Option<String>,
    u64,
    Vec<(String, core::Value)>,
);

/// Reads an item of `add_parallel_edges`.
pub(crate) fn item(obj: &Bound<'_, PyAny>, objects: &Objects) -> PyResult<Item> {
    let n = check_arities(
        obj,
        4..=5,
        "parallel edges must be (u, v, key, weight) or (u, v, key, weight, attrs) tuples",
    )?;
    let (u, v) = (
        check_id(&obj.get_item(0)?, "u")?,
        check_id(&obj.get_item(1)?, "v")?,
    );
    let name = obj.get_item(2)?;
    let name = (!name.is_none()).then(|| key(&name)).transpose()?;
    let weight = check_weight(&obj.get_item(3)?)?;
    let attrs = if n == 5 {
        let attrs = obj.get_item(4)?;
        (!attrs.is_none())
            .then(|| extract_attrs(&attrs, objects))
            .transpose()?
    } else {
        None
    };
    Ok((u, v, name, weight, attrs.unwrap_or_default()))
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
    let (out, objects) = (PyList::empty(py), Objects::default());
    for e in edges {
        objects.next(py)?;
        out.append(edge_tuple(py, e, data)?)?;
    }
    Ok(out)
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
