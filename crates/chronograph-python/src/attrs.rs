//! Conversions between Python objects and attribute values (`chronograph_core::Value`).
//!
//! Python → Value: `bool`, `int` (64-bit signed), `float`, `str`, sequences (`list`, `tuple` or
//! any other `Sequence` except bytes, bytearray and memoryview; stored as lists), mappings with `str` keys,
//! and `None` inside sequences and mappings. Value → Python gives `list` and `dict`.
//! Conversions recurse at most one level beyond `MAX_VALUE_DEPTH`, so self-referencing
//! containers fail cleanly; the core reports values that nest too deeply or are `None` at the
//! top level.

use std::sync::Arc;

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyInt, PyList, PyMapping, PyMemoryView,
    PySequence, PyString, PyTuple,
};

use crate::cancel::{Entries, Objects, entries};
use crate::{check_weight, exc, type_name};

/// Converts a Python object to an attribute value (see the module documentation). `objects` counts
/// what it consists of.
pub(crate) fn to_value(
    obj: &Bound<'_, PyAny>,
    depth: usize,
    objects: &Objects,
) -> PyResult<core::Value> {
    if depth > core::MAX_VALUE_DEPTH + 1 {
        return Err(exc::InvalidValueError::new_err((format!(
            "invalid argument: attribute values may nest at most {} levels deep",
            core::MAX_VALUE_DEPTH
        ),)));
    }
    if obj.is_none() {
        return Ok(core::Value::Null);
    }
    if let Ok(b) = obj.cast::<PyBool>() {
        return Ok(core::Value::Bool(b.is_true()));
    }
    if obj.is_instance_of::<PyInt>() {
        return obj.extract::<i64>().map(core::Value::Int).map_err(|_| {
            exc::LimitExceededError::new_err((
                "integer attribute values must be between -2**63 and 2**63 - 1",
            ))
        });
    }
    if obj.is_instance_of::<PyFloat>() {
        return Ok(core::Value::Float(obj.extract::<f64>()?));
    }
    if let Ok(s) = obj.cast::<PyString>() {
        return Ok(core::Value::Str(Arc::from(s.to_str()?)));
    }
    if obj.is_instance_of::<PyDict>() {
        return map_value(obj, depth, objects, false);
    }
    if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
        return list_value(obj, depth, objects);
    }
    let bytes_like = obj.is_instance_of::<PyBytes>()
        || obj.is_instance_of::<PyByteArray>()
        || obj.is_instance_of::<PyMemoryView>();
    if !bytes_like {
        if obj.cast::<PyMapping>().is_ok() {
            return map_value(obj, depth, objects, false);
        }
        if obj.cast::<PySequence>().is_ok() {
            return list_value(obj, depth, objects);
        }
    }
    Err(PyTypeError::new_err(format!(
        "attribute values must be bool, int, float, str, a sequence (list, tuple, ...) or a \
         mapping with str keys (None only inside a sequence or mapping), not {}",
        type_name(obj)
    )))
}

fn list_value(obj: &Bound<'_, PyAny>, depth: usize, objects: &Objects) -> PyResult<core::Value> {
    let mut values = Vec::new();
    let mut items = obj.try_iter()?;
    while let Some(item) = objects.read(obj.py(), &mut items)? {
        values.push(to_value(&item?, depth + 1, objects)?);
    }
    Ok(core::Value::List(values.into()))
}

pub(crate) fn map_value(
    obj: &Bound<'_, PyAny>,
    depth: usize,
    objects: &Objects,
    parallel_edge: bool,
) -> PyResult<core::Value> {
    let mut map = core::Attrs::new();
    let mut entries = entries_of(obj, "a value must be a mapping")?;
    while let Some(entry) = objects.read(obj.py(), &mut entries)? {
        let (k, v) = entry?;
        let key = check_key(&k)?;
        let value = if parallel_edge && key == "weight" && v.is_instance_of::<PyInt>() {
            let weight = check_weight(&v)?;
            i64::try_from(weight).map_or_else(
                |_| core::Value::Str(weight.to_string().into()),
                core::Value::Int,
            )
        } else {
            to_value(&v, depth + 1, objects)?
        };
        if map.insert(Arc::from(key.as_str()), value).is_some() {
            return Err(exc::InvalidValueError::new_err(format!(
                "mapping key {key:?} occurs twice"
            )));
        }
    }
    Ok(core::Value::Map(Arc::new(map)))
}

/// An attribute key: any `str`.
pub(crate) fn check_key(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    key_of(obj, "attribute keys")
}

/// Any `str`, the empty one included, as one of `what`, which the error names.
pub(crate) fn key_of(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<String> {
    match obj.cast::<PyString>() {
        Ok(s) => Ok(s.to_str()?.to_owned()),
        Err(_) => Err(PyTypeError::new_err(format!(
            "{what} must be str, not {}",
            type_name(obj)
        ))),
    }
}

/// Attribute items extracted from a mapping, in iteration order.
pub(crate) type AttrItems = Vec<(String, core::Value)>;

/// The entries of a `dict` or any other `Mapping` (see [`entries`]); TypeError for other objects.
pub(crate) fn entries_of<'py>(obj: &Bound<'py, PyAny>, expected: &str) -> PyResult<Entries<'py>> {
    let mapping = obj.is_instance_of::<PyDict>() || obj.cast::<PyMapping>().is_ok();
    let entries = if mapping { entries(obj)? } else { None };
    entries.ok_or_else(|| PyTypeError::new_err(format!("{expected}, not {}", type_name(obj))))
}

/// The items of a mapping of attribute keys to values (a `dict` or any `Mapping`).
pub(crate) fn extract_attrs(obj: &Bound<'_, PyAny>, objects: &Objects) -> PyResult<AttrItems> {
    let mut out = Vec::new();
    extract_attrs_into(obj, objects, &mut out)?;
    Ok(out)
}

/// Like [`extract_attrs`], appending to `out` in iteration order: on error, `out` holds the items
/// before the one that failed.
pub(crate) fn extract_attrs_into(
    obj: &Bound<'_, PyAny>,
    objects: &Objects,
    out: &mut AttrItems,
) -> PyResult<()> {
    let mut entries = entries_of(obj, "attributes must be a mapping of str keys to values")?;
    while let Some(entry) = objects.read(obj.py(), &mut entries)? {
        let (k, v) = entry?;
        out.push((check_key(&k)?, to_value(&v, 0, objects)?));
    }
    Ok(())
}

/// The `(element, attributes)` entries of a mapping ``{element: {key: value}}``.
pub(crate) fn elements<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Entries<'py>> {
    entries_of(obj, "expected a mapping of elements to attribute mappings")
}

/// Converts an attribute value to a new Python object, with a [`crate::cancel::check`] now and then.
pub(crate) fn value_to_py<'py>(
    py: Python<'py>,
    value: &core::Value,
) -> PyResult<Bound<'py, PyAny>> {
    let objects = Objects::default();
    value_to_py_each(py, value, &|| objects.next(py))
}

/// [`value_to_py`], with a call of `each` for every object; an error of it ends the conversion.
pub(crate) fn value_to_py_each<'py>(
    py: Python<'py>,
    value: &core::Value,
    each: &dyn Fn() -> PyResult<()>,
) -> PyResult<Bound<'py, PyAny>> {
    convert(py, value, &|py, x| Ok(PyFloat::new(py, x).into_any()), each)
}

/// Like [`value_to_py`], but every NaN becomes an object that pickles as
/// `_float_from_bits(bits)`: pickle protocol 0 writes floats as text, which loses the sign and
/// payload of a NaN, while change sets compare floats bit for bit.
pub(crate) fn value_to_pickle<'py>(
    py: Python<'py>,
    value: &core::Value,
) -> PyResult<Bound<'py, PyAny>> {
    let float = |py, x: f64| {
        if x.is_nan() {
            Ok(Bound::new(py, ExactFloat { bits: x.to_bits() })?.into_any())
        } else {
            Ok(PyFloat::new(py, x).into_any())
        }
    };
    let objects = Objects::default();
    convert(py, value, &float, &|| objects.next(py))
}

fn convert<'py, F>(
    py: Python<'py>,
    value: &core::Value,
    float: &F,
    each: &dyn Fn() -> PyResult<()>,
) -> PyResult<Bound<'py, PyAny>>
where
    F: Fn(Python<'py>, f64) -> PyResult<Bound<'py, PyAny>>,
{
    each()?;
    Ok(match value {
        core::Value::Null => py.None().into_bound(py),
        core::Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        core::Value::Int(i) => i.into_pyobject(py)?.into_any(),
        core::Value::Float(x) => float(py, *x)?,
        core::Value::Str(s) => PyString::new(py, s).into_any(),
        core::Value::List(items) => {
            let list = PyList::empty(py);
            for item in items.iter() {
                list.append(convert(py, item, float, each)?)?;
            }
            list.into_any()
        }
        core::Value::Map(map) => {
            let dict = PyDict::new(py);
            for (k, v) in map.iter() {
                dict.set_item(&**k, convert(py, v, float, each)?)?;
            }
            dict.into_any()
        }
    })
}

/// A float as pickled by [`value_to_pickle`].
#[pyclass(name = "_ExactFloat", module = "chronograph._native", frozen)]
struct ExactFloat {
    bits: u64,
}

#[pymethods]
impl ExactFloat {
    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<(Bound<'py, PyAny>, (u64,))> {
        let restore = py
            .import("chronograph._native")?
            .getattr("_float_from_bits")?;
        Ok((restore, (self.bits,)))
    }
}

/// Pickle support: the float with the IEEE 754 bit pattern ``bits`` (see `value_to_pickle`).
#[pyfunction]
pub(crate) fn _float_from_bits(bits: u64) -> f64 {
    f64::from_bits(bits)
}

/// [`value_to_py`] or [`value_to_pickle`].
pub(crate) type ValueToPy<'py> = fn(Python<'py>, &core::Value) -> PyResult<Bound<'py, PyAny>>;

/// An optional value as a Python object, as `convert` makes it (`None` for "not set").
pub(crate) fn option_to_py<'py>(
    py: Python<'py>,
    value: &Option<core::Value>,
    convert: ValueToPy<'py>,
) -> PyResult<Bound<'py, PyAny>> {
    match value {
        Some(v) => convert(py, v),
        None => Ok(py.None().into_bound(py)),
    }
}

/// An attribute map as a new `dict` (keys in UTF-8 byte order), with a check now and then.
pub(crate) fn attrs_to_dict<'py>(
    py: Python<'py>,
    attrs: &core::Attrs,
) -> PyResult<Bound<'py, PyDict>> {
    let (dict, objects) = (PyDict::new(py), Objects::default());
    for (k, v) in attrs {
        dict.set_item(&**k, value_to_py_each(py, v, &|| objects.next(py))?)?;
    }
    Ok(dict)
}

/// A weight or an attribute value carried in exception arguments, converted to Python when the
/// exception is raised (`None` for absent or not set).
pub(crate) enum Slot {
    Weight(Option<u64>),
    Value(Option<core::Value>),
}

/// The node (a `str`) or edge (a `(u, v)` tuple) of an attribute error, for exception arguments.
pub(crate) struct Target(pub(crate) core::AttrTarget);

impl<'py> IntoPyObject<'py> for Target {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> Result<Self::Output, Self::Error> {
        match self.0 {
            core::AttrTarget::Node(n) => Ok(PyString::new(py, &n).into_any()),
            core::AttrTarget::Edge(u, v) => Ok((u, v).into_pyobject(py)?.into_any()),
            other => Ok(PyString::new(py, &other.to_string()).into_any()),
        }
    }
}

impl<'py> IntoPyObject<'py> for Slot {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> Result<Self::Output, Self::Error> {
        match self {
            Slot::Weight(Some(w)) => Ok(w.into_pyobject(py)?.into_any()),
            Slot::Weight(None) => Ok(py.None().into_bound(py)),
            // (Nothing stops the making of an exception.)
            Slot::Value(Some(v)) => value_to_py_each(py, &v, &|| Ok(())),
            Slot::Value(None) => Ok(py.None().into_bound(py)),
        }
    }
}
