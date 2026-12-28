//! The arrays of a compressed adjacency for ``chronograph._csr``.

use chronograph_core as core;
use core::algorithms::{arc_values, compressed_adjacency};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString, PyTuple};

use crate::cancel::{Compute, Objects};
use crate::{IntoPyResult, PySnapshot, exc};

/// Numbers as they lie in memory.
fn raw<'py, const N: usize, T: Copy>(
    py: Python<'py>,
    numbers: &[T],
    bytes: impl Fn(T) -> [u8; N],
) -> PyResult<Bound<'py, PyBytes>> {
    PyBytes::new_with(py, numbers.len() * N, |out| {
        for (out, &number) in out.as_chunks_mut::<N>().0.iter_mut().zip(numbers) {
            *out = bytes(number);
        }
        Ok(())
    })
}

/// ``(nodes, indptr, indices, weights, directed)``: the node IDs by index and the memory of the arrays,
/// ``int64``, ``int32`` and ``uint64``, or ``float64`` for the values of the attribute ``weight``.
type Arrays<'py> = (
    Bound<'py, PyTuple>,
    Bound<'py, PyBytes>,
    Bound<'py, PyBytes>,
    Bound<'py, PyBytes>,
    bool,
);

#[pyfunction]
#[pyo3(signature = (snapshot, weight = None, reverse = false))]
fn _csr_arrays<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weight: Option<&str>,
    reverse: bool,
) -> PyResult<Arrays<'py>> {
    let (s, name) = (snapshot.inner.clone(), weight.map(str::to_owned));
    let (csr, values) = py
        .compute(move || {
            let values = name.map(|name| arc_values(&s, &name, reverse));
            (compressed_adjacency(&s), values)
        })
        .map(|(csr, values)| values.transpose().map(|values| (csr, values)))?
        .py()?;
    if i32::try_from(csr.ids().len()).is_err() {
        let message = "more than 2**31 - 1 nodes do not fit into the int32 indices of an array";
        return Err(exc::LimitExceededError::new_err(message));
    }
    let (offsets, ends, weights) = if reverse {
        (csr.in_offsets(), csr.in_sources(), csr.in_weights())
    } else {
        (csr.out_offsets(), csr.out_targets(), csr.out_weights())
    };
    let objects = Objects::default();
    let mut nodes = Vec::with_capacity(csr.ids().len());
    for id in csr.ids() {
        objects.next(py)?;
        nodes.push(PyString::new(py, id));
    }
    let weights = match values {
        Some(values) => raw(py, &values, f64::to_ne_bytes)?,
        None => raw(py, weights, u64::to_ne_bytes)?,
    };
    Ok((
        PyTuple::new(py, nodes)?,
        raw(py, offsets, |at| (at as i64).to_ne_bytes())?,
        raw(py, ends, |node| (node as i32).to_ne_bytes())?,
        weights,
        csr.is_directed(),
    ))
}

/// The row of every entry (``int32``), from the memory of ``indptr``.
#[pyfunction]
fn _csr_rows<'py>(py: Python<'py>, indptr: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
    let offsets = indptr.as_chunks::<8>().0;
    let offsets = offsets.iter().map(|&at| i64::from_ne_bytes(at) as usize);
    let entries = offsets.clone().next_back().unwrap_or(0);
    PyBytes::new_with(py, entries * 4, |out| {
        let ends = offsets.skip(1);
        let mut done = 0;
        for (row, end) in ends.enumerate() {
            let row = (row as i32).to_ne_bytes();
            out[done * 4..end * 4].as_chunks_mut::<4>().0.fill(row);
            done = end;
        }
        Ok(())
    })
}

/// Adds the functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_csr_arrays, m)?)?;
    m.add_function(wrap_pyfunction!(_csr_rows, m)?)?;
    Ok(())
}
