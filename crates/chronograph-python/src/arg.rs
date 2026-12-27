//! Numeric arguments. PyO3 reads an int into a fixed-width type, or a number into a float, with a
//! plain ``OverflowError`` for a value out of range, and takes ``True`` for 1. Here a value out of
//! range is a ``LimitExceededError`` and a value of another type a ``TypeError``, and both name the
//! argument.
//!
//! ``#[pyo3(from_py_with = arg::seed)] seed: u64`` reads the parameter ``seed``; what containers
//! hold goes through [`read`].

use std::fmt::Display;

use pyo3::exceptions::{PyOverflowError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyInt};

use crate::{exc, type_name};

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

/// Reads an int, or an object that stands for one (``__index__``, which NumPy's integers have).
fn integer<'py, T>(obj: &Bound<'py, PyAny>, name: &dyn Display, range: &str) -> PyResult<T>
where
    T: for<'a> FromPyObject<'a, 'py, Error = PyErr>,
{
    let wrong_type = || wrong_type(obj, name, "an int");
    if obj.is_instance_of::<PyBool>() {
        return Err(wrong_type());
    }
    let int = if obj.is_instance_of::<PyInt>() {
        obj.clone()
    } else {
        let index = obj.getattr("__index__").map_err(|_| wrong_type())?;
        let int = index.call0().map_err(|e| {
            if e.is_instance_of::<PyTypeError>(obj.py()) {
                wrong_type()
            } else {
                e
            }
        })?;
        if !int.is_instance_of::<PyInt>() {
            return Err(wrong_type());
        }
        int
    };
    // Nothing but the conversion runs from here on, so a failure means the range, whatever its class:
    // for a negative number in 128 unsigned bits that depends on the ABI of the build.
    int.extract::<T>().map_err(|_| out_of_range(name, range))
}

macro_rules! integers {
    ($($t:ty: $range:expr;)*) => {$(
        impl Number for $t {
            fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
                integer(obj, name, $range)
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
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        if obj.is_instance_of::<PyBool>() {
            return Err(wrong_type(obj, name, "a number"));
        }
        obj.extract::<f64>().map_err(|e| {
            let py = obj.py();
            if e.is_instance_of::<PyOverflowError>(py) {
                out_of_range(name, "the range of a float")
            } else if e.is_instance_of::<PyTypeError>(py) {
                wrong_type(obj, name, "a number")
            } else {
                e
            }
        })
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
        let (a, b) = obj.extract::<(Bound<'_, PyAny>, Bound<'_, PyAny>)>()?;
        let item = |x| T::read(x, &format_args!("an item of {name}"));
        Ok((item(&a)?, item(&b)?))
    }
}

impl<T: Number> Number for Vec<T> {
    fn read(obj: &Bound<'_, PyAny>, name: &dyn Display) -> PyResult<Self> {
        obj.extract::<Vec<Bound<'_, PyAny>>>()?
            .iter()
            .map(|x| T::read(x, &format_args!("an item of {name}")))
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
    max_facts max_iter max_iterations max_level max_nodes max_solutions max_tries max_work
    min_age_seconds n n1 n2 niter nrand nswap number_of_nodes p p_in p_out port properties q r
    radius resolution rotate scale seed sizes structure_noise synonyms theta threshold timeout
    timestamp tol tolerance variable walk_length walks_per_node work_limit
}
