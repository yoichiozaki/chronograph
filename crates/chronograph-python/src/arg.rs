//! Numeric arguments, and iterable ones that may be left out ([`Items`]). PyO3 reads an int into a fixed-width type, or a number into a float, with a
//! plain ``OverflowError`` for a value out of range, and takes ``True`` for 1. Here a value out of
//! range is a ``LimitExceededError`` and a value of another type a ``TypeError``, and both name the
//! argument. An exception that ``__index__`` or ``__float__`` of a caller's class raises is neither: it
//! comes through as it is.
//!
//! ``#[pyo3(from_py_with = arg::seed)] seed: u64`` reads the parameter ``seed``; what containers
//! hold goes through [`read`].

use std::fmt::Display;

use chronograph_core::algorithms as alg;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyTuple, PyType};

use crate::cancel::items;
use crate::lp::int_to_big;
use crate::{exc, type_name};

/// An iterable argument with ``()`` for its default. ``None`` is not another way to leave it out: it is
/// what a lookup without a result returns, and as wrong as any other object that is no iterable.
pub(crate) struct Items<'py>(Option<Bound<'py, PyAny>>);

impl<'py> Items<'py> {
    pub(crate) const LEFT_OUT: Self = Self(None);

    /// The argument, unless it was left out.
    pub(crate) fn given(&self) -> Option<&Bound<'py, PyAny>> {
        self.0.as_ref()
    }
}

impl<'py> FromPyObject<'_, 'py> for Items<'py> {
    type Error = PyErr;

    fn extract(obj: Borrowed<'_, 'py, PyAny>) -> PyResult<Self> {
        Ok(Self(Some(obj.to_owned())))
    }
}

/// What a numeric argument holds: numbers, optional ones, pairs and sequences of them.
pub(crate) trait Number: Sized {
    /// Reads `obj`, called `name` in errors.
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self>;
}

/// The number `obj`, called `name` in errors.
pub(crate) fn read<T: Number>(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<T> {
    T::read(obj, name)
}

fn wrong_type(obj: &Bound<'_, PyAny>, name: &dyn Display, kind: &str) -> PyErr {
    PyTypeError::new_err(format!("{name} must be {kind}, not {}", type_name(obj)))
}

fn out_of_range(name: &dyn Display, range: &str) -> PyErr {
    exc::LimitExceededError::new_err((format!("{name} must be in {range}"),))
}

/// The int that Python takes `obj` for (``operator.index``): what an int stores, whatever a subclass of
/// ``int`` overrides, or what ``__index__`` of the type returns, whose exceptions come through. No
/// method of the result is a caller's.
pub(crate) fn index<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyInt>> {
    static INDEX: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    if let Ok(int) = obj.cast_exact::<PyInt>() {
        return Ok(int.clone());
    }
    let int = INDEX.import(obj.py(), "operator", "index")?.call1((obj,))?;
    Ok(int.cast_into()?)
}

/// What Python calls for the special method `method` of `obj`: the first one of that name in the type
/// and its bases, not in the object. No code of a caller runs. The attributes ``__mro__`` and
/// ``__dict__`` of a class can be those of its metaclass, so ``type`` itself reads them, and what is
/// found is not bound, for a descriptor can have a method for objects and none for the class.
fn special<'py>(obj: &Bound<'py, PyAny>, method: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    static READERS: PyOnceLock<[Py<PyAny>; 2]> = PyOnceLock::new();
    let py = obj.py();
    let [bases, namespace] = READERS.get_or_try_init(py, || {
        let own = py.get_type::<PyType>().getattr("__dict__")?;
        let read = |name| PyResult::Ok(own.get_item(name)?.getattr("__get__")?.unbind());
        PyResult::Ok([read("__mro__")?, read("__dict__")?])
    })?;
    for class in bases.bind(py).call1((obj.get_type(),))?.try_iter()? {
        let namespace = namespace.bind(py).call1((class?,))?;
        if namespace.contains(method)? {
            return namespace.get_item(method).map(Some);
        }
    }
    Ok(None)
}

/// Whether `obj` is a ``collections.abc.Mapping``. Python code finds that out, and a `cast` would swallow what the
/// handler of a signal raises there.
pub(crate) fn is_mapping(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    static MAPPING: PyOnceLock<Py<PyType>> = PyOnceLock::new();
    Ok(obj.is_instance_of::<PyDict>()
        || obj.is_instance(MAPPING.import(obj.py(), "collections.abc", "Mapping")?)?)
}

/// Whether `obj` is a ``collections.abc.Sequence`` (see [`is_mapping`]).
pub(crate) fn is_sequence(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    static SEQUENCE: PyOnceLock<Py<PyType>> = PyOnceLock::new();
    Ok(obj.is_instance_of::<PyList>()
        || obj.is_instance_of::<PyTuple>()
        || obj.is_instance(SEQUENCE.import(obj.py(), "collections.abc", "Sequence")?)?)
}

/// Whether Python takes `obj` for an int (see [`index`]).
pub(crate) fn is_index(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(obj.is_instance_of::<PyInt>() || special(obj, "__index__")?.is_some())
}

/// [`index`] of an argument that must be `kind` (an int or a number), which ``True`` is not.
pub(crate) fn to_int<'py>(
    obj: &Bound<'py, PyAny>,
    name: &dyn Display,
    kind: &str,
) -> PyResult<Bound<'py, PyInt>> {
    // This is found out before the method runs, which can change its class.
    if obj.is_instance_of::<PyBool>() || !is_index(obj)? {
        return Err(wrong_type(obj, name, kind));
    }
    index(obj)
}

/// The int `obj`, called `name` in errors, or an object that stands for one (``__index__``, which
/// NumPy's integers have); None if `T` cannot hold the number.
pub(crate) fn int<'py, T>(obj: &Bound<'py, PyAny>, name: &dyn Display) -> PyResult<Option<T>>
where
    T: for<'a> FromPyObject<'a, 'py, Error = PyErr>,
{
    // The conversion of a plain int fails for its size only, whatever the class of the exception: for a
    // negative number in 128 unsigned bits that depends on the ABI of the build.
    Ok(to_int(obj, name, "an int")?.extract::<T>().ok())
}

macro_rules! integers {
    ($($t:ty: $range:expr;)*) => {$(
        impl Number for $t {
            fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
                int(obj, name)?.ok_or_else(|| out_of_range(name, $range))
            }
        }
    )*};
}

integers! {
    u16: "0..=2**16 - 1";
    u32: "0..=2**32 - 1";
    u64: "0..=2**64 - 1";
    usize: if usize::BITS == 64 { "0..=2**64 - 1" } else { "0..=2**32 - 1" };
    u128: "0..=2**128 - 1";
    i64: "-2**63..=2**63 - 1";
    i128: "-2**127..=2**127 - 1";
}

impl Number for f64 {
    /// As the functions of Python's ``math`` read numbers: what a float stores, or else what
    /// ``__float__`` or ``__index__`` of the type returns.
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        if let Ok(float) = obj.cast::<PyFloat>() {
            return Ok(float.value());
        }
        // Any other method than that of an `int` is a caller's, and so is whatever it raises.
        let int = obj.py().get_type::<PyInt>();
        if !obj.is_exact_instance_of::<PyInt>()
            && let Some(method) = special(obj, "__float__")?
            && !(obj.is_instance(&int)? && method.is(&int.getattr("__float__")?))
        {
            return obj.extract();
        }
        // As for the integers, the conversion of a plain int fails for its size only.
        to_int(obj, name, "a number")?
            .extract::<f64>()
            .map_err(|_| out_of_range(name, "the range of a float"))
    }
}

impl Number for alg::Cutoff {
    /// An int stays one, for a float can lose its last digits. So `__index__` comes before `__float__`,
    /// unlike for the other floats; NumPy's arrays and similar types have both and refuse the first
    /// (`TypeError`) if they hold a float.
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        if !obj.is_instance_of::<PyFloat>() && !obj.is_instance_of::<PyBool>() && is_index(obj)? {
            let or_float = special(obj, "__float__")?.is_some();
            match int_to_big(obj) {
                Ok(int) if int.to_f64().is_finite() => return Ok(int.into()),
                Ok(_) => return Err(out_of_range(name, "the range of a float")),
                Err(e) if or_float && e.is_instance_of::<PyTypeError>(obj.py()) => {}
                Err(e) => return Err(e),
            }
        }
        f64::read(obj, name).map(|x| Some(x).into())
    }
}

impl<T: Number> Number for Option<T> {
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        if obj.is_none() {
            Ok(None)
        } else {
            T::read(obj, name).map(Some)
        }
    }
}

impl<T: Number> Number for (T, T) {
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        let got = match obj.cast::<PyTuple>() {
            Ok(pair) if pair.len() == 2 => {
                let item = |i| T::read(&pair.get_item(i)?, &format_args!("an item of {name}"));
                return Ok((item(0)?, item(1)?));
            }
            Ok(tuple) => format!("one of {}", tuple.len()),
            Err(_) => type_name(obj),
        };
        Err(PyTypeError::new_err(format!(
            "{name} must be a tuple of two numbers, not {got}"
        )))
    }
}

impl<T: Number> Number for Vec<T> {
    /// Each item is read before the next one is asked for: a sequence can make them in one object.
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        // As ``PySequence_Check`` tells a sequence. For ``collections.abc``, NumPy's arrays are none.
        let sequence =
            crate::cancel::_sequence_allowed(obj)? && special(obj, "__getitem__")?.is_some();
        if !sequence {
            return Err(wrong_type(obj, name, "a sequence"));
        }
        items(obj)?
            .map(|x| T::read(&x?, &format_args!("an item of {name}")))
            .collect()
    }
}

macro_rules! parameters {
    ($($name:ident)*) => {$(
        pub(crate) fn $name<T: Number>(obj: &Bound<'_, PyAny>) -> PyResult<T> {
            read(obj, &stringify!($name))
        }
    )*};
}

parameters! {
    alpha aspect_ratio best_n beta center classes constraint cost cutoff d damping depth_limit
    digest_size disjointness drop epsilon exact_limit extra h importance_factor iterations k
    keep_last l label_noise length_bound levels limit lock_timeout log2m m m1 m2 max_distance
    max_facts max_iter max_iterations max_level max_moves max_nodes max_pivots max_rows
    max_solutions max_tries max_updates max_work min_age_seconds n n1 n2 niter nrand nswap number_of_nodes p
    p_in p_out port properties q r radius resolution rotate scale seed sizes structure_noise
    synonyms theta threshold timeout timestamp tol tolerance variable walk_length walks_per_node
    work_limit
}
