//! Bindings of `chronograph_core::algorithms`, re-exported by `chronograph.algorithms`.
//!
//! Every function converts its arguments, runs the core algorithm with the interpreter
//! detached (except A* with a Python heuristic) and converts the result with [`ToPy`]: node
//! maps become dicts, lists become lists and pairs become tuples.

use std::collections::BTreeMap;
use std::sync::Arc;

use pyo3::IntoPyObjectExt;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::cancel::{Objects, items};
use crate::{PySnapshot, check_id, extract_pair};

mod advanced;
mod basic;
mod extra;
mod generators;
mod real;
mod structure;
mod temporal;

/// Conversion of algorithm results into Python objects.
pub(crate) trait ToPy {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>>;
}

impl ToPy for Arc<str> {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(PyString::new(py, self).into_any())
    }
}

impl ToPy for String {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(PyString::new(py, self).into_any())
    }
}

impl ToPy for chronograph_core::Value {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        crate::attrs::value_to_py(py, self)
    }
}

macro_rules! scalar_to_py {
    ($($t:ty),*) => {$(
        impl ToPy for $t {
            fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
                (*self).into_bound_py_any(py)
            }
        }
    )*};
}
scalar_to_py!(bool, u8, u32, u64, u128, usize, i64, i128, f64);

impl<T: ToPy> ToPy for Vec<T> {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let (list, objects) = (PyList::empty(py), Objects::default());
        for x in self {
            objects.next(py)?;
            list.append(x.to_py(py)?)?;
        }
        Ok(list.into_any())
    }
}

impl<T: ToPy> ToPy for Option<T> {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        match self {
            Some(x) => x.to_py(py),
            None => Ok(py.None().into_bound(py)),
        }
    }
}

impl<A: ToPy, B: ToPy> ToPy for (A, B) {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(PyTuple::new(py, [self.0.to_py(py)?, self.1.to_py(py)?])?.into_any())
    }
}

impl<A: ToPy, B: ToPy, C: ToPy> ToPy for (A, B, C) {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let items = [self.0.to_py(py)?, self.1.to_py(py)?, self.2.to_py(py)?];
        Ok(PyTuple::new(py, items)?.into_any())
    }
}

impl<K: ToPy, V: ToPy> ToPy for BTreeMap<K, V> {
    fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let (d, objects) = (PyDict::new(py), Objects::default());
        for (k, v) in self {
            objects.next(py)?;
            d.set_item(k.to_py(py)?, v.to_py(py)?)?;
        }
        Ok(d.into_any())
    }
}

pub(crate) type Out<'py> = PyResult<Bound<'py, PyAny>>;

/// Node IDs from an iterable of `str` (a bare `str` is rejected rather than split).
pub(crate) fn ids(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<String>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "{what} must be an iterable of node IDs, not a str"
        )));
    }
    items(obj)?.map(|item| check_id(&item?, what)).collect()
}

/// One node ID or an iterable of node IDs.
pub(crate) fn one_or_many(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<String>> {
    if obj.is_instance_of::<PyString>() {
        Ok(vec![check_id(obj, what)?])
    } else {
        ids(obj, what)
    }
}

pub(crate) fn opt_id(obj: Option<&Bound<'_, PyAny>>, what: &str) -> PyResult<Option<String>> {
    obj.map(|o| check_id(o, what)).transpose()
}

pub(crate) fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// `(u, v)` pairs from an iterable of pairs (a bare `str` is rejected).
pub(crate) fn pairs(obj: &Bound<'_, PyAny>) -> PyResult<Vec<(String, String)>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(
            "pairs must be an iterable of (u, v) pairs, not a str",
        ));
    }
    items(obj)?.map(|item| extract_pair(&item?)).collect()
}

pub(crate) fn pair_refs(v: &[(String, String)]) -> Vec<(&str, &str)> {
    v.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
}

/// The `(key, value)` pairs of a dict, copied before any of them is converted: a conversion
/// can run Python code (`__float__`, `__index__`, `__hash__`, a generator) that mutates the
/// dict, which a live dict iterator must not see.
pub(crate) fn dict_items<'py>(
    d: &Bound<'py, PyDict>,
) -> PyResult<Vec<(Bound<'py, PyAny>, Bound<'py, PyAny>)>> {
    d.items()
        .iter()
        .map(|item| Ok((item.get_item(0)?, item.get_item(1)?)))
        .collect()
}

/// Groups of node IDs from an iterable of iterables (communities, blocks of a partition).
pub(crate) fn groups(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<Vec<String>>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "{what} must be an iterable of node collections, not a str"
        )));
    }
    items(obj)?.map(|group| ids(&group?, what)).collect()
}

pub(crate) fn group_refs(v: &[Vec<String>]) -> Vec<Vec<&str>> {
    v.iter().map(|g| refs(g)).collect()
}

pub(crate) fn snapshot_result(inner: chronograph_core::Snapshot) -> PySnapshot {
    PySnapshot { inner }
}

/// Registers every algorithm function in the native module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    basic::register(m)?;
    structure::register(m)?;
    extra::register(m)?;
    advanced::register(m)?;
    real::register(m)?;
    temporal::register(m)?;
    generators::register(m)
}
