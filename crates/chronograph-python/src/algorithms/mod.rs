//! Bindings of `chronograph_core::algorithms`, re-exported by `chronograph.algorithms`.
//!
//! Every function converts its arguments, runs the core algorithm with the interpreter
//! detached (except A* with a Python heuristic) and converts the result with [`ToPy`]: node
//! maps become dicts, lists become lists and pairs become tuples.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use pyo3::IntoPyObjectExt;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::cancel::{Objects, items};
use crate::{PySnapshot, arg, check_id, exc, extract_pair};

// Templates for functions of one graph, for the modules below.

/// A function without other arguments that can fail.
macro_rules! plain {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g)).py()?.to_py(py)
        }
    };
}

/// A function without other arguments that cannot fail.
macro_rules! infallible {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g))?.to_py(py)
        }
    };
}

/// A function with the keyword `weighted`, which has the default `$default`.
macro_rules! weighted {
    ($(#[$doc:meta])* $name:ident, $default:tt) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weighted = $default))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            weighted: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g, weighted)).py()?.to_py(py)
        }
    };
}

mod advanced;
mod basic;
mod extra;
mod generators;
mod real;
mod structure;
mod temporal;

/// Convert each entry before asking for the next one: a mapping can reuse its values.
fn mapping<'py, K: Eq + std::hash::Hash + Clone, V>(
    obj: &Bound<'py, PyAny>,
    what: &str,
    key: impl Fn(&Bound<'py, PyAny>) -> PyResult<K>,
    mut read: impl FnMut(&K, Bound<'py, PyAny>) -> PyResult<V>,
) -> PyResult<Vec<(K, V)>> {
    let mut entries = crate::attrs::entries_of(obj, &format!("{what} must be a mapping"))?;
    let objects = Objects::default();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while let Some(entry) = objects.read(obj.py(), &mut entries)? {
        let (k, v) = entry?;
        let k = key(&k)?;
        if !seen.insert(k.clone()) {
            return Err(exc::InvalidValueError::new_err((format!(
                "the same key appears more than once in {what}"
            ),)));
        }
        let value = read(&k, v)?;
        out.push((k, value));
    }
    Ok(out)
}

fn node_mapping<'py, V>(
    obj: &Bound<'py, PyAny>,
    what: &str,
    mut read: impl FnMut(&str, Bound<'py, PyAny>) -> PyResult<V>,
) -> PyResult<Vec<(String, V)>> {
    mapping(obj, what, |k| check_id(k, "node"), |k, v| read(k, v))
}

/// The number that the dict `numbers` holds for `value`, which can be any hashable object. A new
/// one gets `next`.
fn number_of(
    numbers: &Bound<'_, PyDict>,
    value: &Bound<'_, PyAny>,
    next: usize,
) -> PyResult<usize> {
    match numbers.get_item(value)? {
        Some(number) => number.extract(),
        None => {
            numbers.set_item(value, next)?;
            Ok(next)
        }
    }
}

fn edge_mapping<'py, V>(
    obj: &Bound<'py, PyAny>,
    what: &str,
    read: impl Fn(Bound<'py, PyAny>) -> PyResult<V>,
) -> PyResult<Vec<((String, String), V)>> {
    mapping(obj, what, extract_pair, |_, v| read(v))
}

fn integer_mapping<'py, V>(
    obj: &Bound<'py, PyAny>,
    what: &str,
    read: impl Fn(Bound<'py, PyAny>) -> PyResult<V>,
) -> PyResult<Vec<(i64, V)>> {
    mapping(
        obj,
        what,
        |k| arg::read(k, &format_args!("a layer of {what}")),
        |_, v| read(v),
    )
}

/// Conversion of algorithm results into Python objects.
/// The communities of a search that has ended, otherwise ConvergenceError with those that it has so far.
fn communities_to_py<'py>(
    py: Python<'py>,
    (found, ended): (Vec<Vec<Arc<str>>>, bool),
    max_moves: Option<u32>,
) -> PyResult<Bound<'py, PyAny>> {
    let found = found.to_py(py)?;
    match max_moves {
        Some(limit) if !ended => {
            let message = chronograph_core::Error::NoConvergence(limit).to_string();
            let nothing = || None::<u32>; // what belongs to integer programs
            let args = (
                message,
                limit,
                nothing(),
                nothing(),
                nothing(),
                found.unbind(),
            );
            Err(exc::ConvergenceError::new_err(args))
        }
        _ => Ok(found),
    }
}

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

fn path_ids(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<String>> {
    crate::cancel::sequence(obj, "an ordered iterable of node IDs")?
        .map(|item| check_id(&item?, what))
        .collect()
}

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
    PySnapshot::from(inner)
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
