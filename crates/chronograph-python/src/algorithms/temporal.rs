//! Bindings of the temporal (time-respecting) path functions and time windows. Contacts come
//! from the edge attributes ``time`` and ``duration``; times are ints or floats.

use chronograph_core::{self as core, algorithms as alg};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyFloat, PyTuple};

use super::{Out, ToPy, snapshot_result};
use crate::cancel::{Compute, Objects};
use crate::{IntoPyResult, PySnapshot, arg, check_id, type_name};

/// A time bound: what Python takes for an int (of 64 bits), or a float.
fn instant(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<core::Value> {
    if obj.is_instance_of::<PyFloat>() {
        return crate::attrs::to_value(obj, 0, &Objects::default());
    }
    if !obj.is_instance_of::<PyBool>() && arg::is_index(obj)? {
        return arg::read(obj, &what).map(core::Value::Int);
    }
    Err(PyTypeError::new_err(format!(
        "{what} must be an int or a float, not {}",
        type_name(obj)
    )))
}

fn opt_instant(obj: Option<&Bound<'_, PyAny>>, what: &str) -> PyResult<Option<core::Value>> {
    obj.map(|o| instant(o, what)).transpose()
}

struct Leg(alg::TemporalLeg);

impl ToPy for Leg {
    fn to_py<'py>(&self, py: Python<'py>) -> Out<'py> {
        let leg = &self.0;
        let items = [
            leg.u.to_py(py)?,
            leg.v.to_py(py)?,
            leg.key.to_py(py)?,
            leg.position.to_py(py)?,
            leg.departure.to_py(py)?,
            leg.arrival.to_py(py)?,
        ];
        Ok(PyTuple::new(py, items)?.into_any())
    }
}

/// ``{node: earliest arrival time}`` from ``source``, leaving no earlier than ``start`` and
/// arriving no later than ``end`` (None: no limit), over the contacts in the edge attributes
/// ``time`` (a number or a list) and ``duration`` (default 0). The source maps to ``start``.
#[pyfunction]
#[pyo3(signature = (snapshot, source, start, *, end = None, time = "time", duration = "duration"))]
fn earliest_arrival_times<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    start: &Bound<'_, PyAny>,
    end: Option<&Bound<'_, PyAny>>,
    time: &str,
    duration: &str,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let (start, end) = (instant(start, "start")?, opt_instant(end, "end")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    py.compute(move || alg::earliest_arrival_times(&g, &s, &start, end.as_ref(), &time, &duration))
        .py()?
        .to_py(py)
}

/// One earliest-arrival path from ``source`` to ``target`` as its contacts ``(u, v, departure)``,
/// or None if ``target`` cannot be reached in the window (``[]`` when they are equal).
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, start, *, end = None, time = "time", duration = "duration"))]
#[allow(clippy::too_many_arguments)]
fn earliest_arrival_path<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    start: &Bound<'_, PyAny>,
    end: Option<&Bound<'_, PyAny>>,
    time: &str,
    duration: &str,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    let (start, end) = (instant(start, "start")?, opt_instant(end, "end")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    py.compute(move || {
        alg::earliest_arrival_path(&g, &s, &t, &start, end.as_ref(), &time, &duration)
    })
    .py()?
    .to_py(py)
}

/// The path of ``earliest_arrival_path`` in detail: ``(u, v, key, position, departure,
/// arrival)`` for each contact, with the key of the parallel edge (None unless in a multigraph)
/// and which of its times it is, from 0.
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, start, *, end = None, time = "time", duration = "duration"))]
#[allow(clippy::too_many_arguments)]
fn earliest_arrival_legs<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    start: &Bound<'_, PyAny>,
    end: Option<&Bound<'_, PyAny>>,
    time: &str,
    duration: &str,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    let (start, end) = (instant(start, "start")?, opt_instant(end, "end")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    py.compute(move || {
        let legs = alg::earliest_arrival_legs(&g, &s, &t, &start, end.as_ref(), &time, &duration)?;
        Ok(legs.map(|legs| legs.into_iter().map(Leg).collect::<Vec<_>>()))
    })
    .py()?
    .to_py(py)
}

/// ``{node: latest departure time}`` towards ``target``: the latest time each node can be left
/// and still reach ``target`` by ``end``, departing no earlier than ``start``. The target maps to
/// ``end``.
#[pyfunction]
#[pyo3(signature = (snapshot, target, end, *, start = None, time = "time", duration = "duration"))]
fn latest_departure_times<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    target: &Bound<'_, PyAny>,
    end: &Bound<'_, PyAny>,
    start: Option<&Bound<'_, PyAny>>,
    time: &str,
    duration: &str,
) -> Out<'py> {
    let (g, t) = (snapshot.inner.clone(), check_id(target, "target")?);
    let (end, start) = (instant(end, "end")?, opt_instant(start, "start")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    py.compute(move || alg::latest_departure_times(&g, &t, &end, start.as_ref(), &time, &duration))
        .py()?
        .to_py(py)
}

/// ``{node: shortest duration}`` (arrival minus departure from ``source``) of temporal paths
/// within the window; 0 for the source.
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, start = None, end = None, time = "time", duration = "duration"))]
fn fastest_temporal_durations<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    start: Option<&Bound<'_, PyAny>>,
    end: Option<&Bound<'_, PyAny>>,
    time: &str,
    duration: &str,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let (start, end) = (opt_instant(start, "start")?, opt_instant(end, "end")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    py.compute(move || {
        alg::fastest_temporal_durations(&g, &s, start.as_ref(), end.as_ref(), &time, &duration)
    })
    .py()?
    .to_py(py)
}

/// ``{node: smallest total duration}`` of temporal paths from ``source`` within the window, or
/// with ``hops=True`` the fewest contacts (ints); 0 for the source.
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, start = None, end = None, time = "time", duration = "duration", hops = false))]
#[allow(clippy::too_many_arguments)]
fn shortest_temporal_distances<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    start: Option<&Bound<'_, PyAny>>,
    end: Option<&Bound<'_, PyAny>>,
    time: &str,
    duration: &str,
    hops: bool,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    let (start, end) = (opt_instant(start, "start")?, opt_instant(end, "end")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    py.compute(move || {
        alg::shortest_temporal_distances(
            &g,
            &s,
            start.as_ref(),
            end.as_ref(),
            &time,
            &duration,
            hops,
        )
    })
    .py()?
    .to_py(py)
}

/// The graph restricted to the contacts with ``start <= time < end``: every node, and every
/// edge with such a contact (list-valued ``time`` and ``duration`` reduced to them). Ints and
/// floats compare by value, as in Python, so contacts at one instant are in the same windows.
/// A new Snapshot that starts its own lineage.
#[pyfunction]
#[pyo3(signature = (snapshot, start, end, *, time = "time", duration = "duration"))]
fn time_window(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    start: &Bound<'_, PyAny>,
    end: &Bound<'_, PyAny>,
    time: &str,
    duration: &str,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let (start, end) = (instant(start, "start")?, instant(end, "end")?);
    let (time, duration) = (time.to_owned(), duration.to_owned());
    let inner = py
        .compute(move || alg::time_window(&g, &start, &end, &time, &duration))
        .py()?;
    Ok(snapshot_result(inner))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    add!(
        earliest_arrival_times,
        earliest_arrival_path,
        earliest_arrival_legs,
        latest_departure_times,
        fastest_temporal_durations,
        shortest_temporal_distances,
        time_window,
    );
    Ok(())
}
