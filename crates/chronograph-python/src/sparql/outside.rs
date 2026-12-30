//! The functions of the program that answer `SERVICE` and `LOAD`.
//!
//! The query runs detached from the interpreter, and is attached to it only while the function runs. An
//! exception of the function goes through the core as an error, which `SILENT` can ignore, and is kept
//! here meanwhile, so that the caller gets the same one.

use std::sync::{Arc, Mutex, PoisonError};

use chronograph_core as core;
use core::rdf;
use core::sparql::{Document, Loader, Service};
use pyo3::call::PyCallArgs;
use pyo3::exceptions::{PyException, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyTuple;

use crate::{PySnapshot, cancel, exc, str_of};

/// The last exception of the functions of one call, and the error that stands for it in the core.
#[derive(Clone, Default)]
pub(super) struct Kept(Arc<Mutex<Option<(core::Error, PyErr)>>>);

impl Kept {
    fn keep(&self, error: core::Error, exception: PyErr) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let before = kept.replace((error, exception));
        // (Letting go of an exception can run code of the program.)
        drop(kept);
        drop(before);
    }

    /// The exception for an error of the call: that of a function if it is the reason.
    pub(super) fn raised(&self, e: core::Error, other: impl FnOnce(core::Error) -> PyErr) -> PyErr {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        match kept {
            Some((error, exception)) if error == e => exception,
            _ => other(e),
        }
    }
}

/// The class and the text of an exception, or what the handler of a signal has raised meanwhile.
fn told(py: Python<'_>, e: &PyErr) -> PyResult<String> {
    let value = e.value(py);
    let class = value.get_type().qualname()?;
    let text = match str_of(value) {
        Err(e) if e.is_instance_of::<PyException>(py) => untold(py, value, e)?,
        text => text?,
    };
    Ok(format!("{}: {text}", class.to_string_lossy()))
}

/// The text for an exception whose ``str()`` has raised `first`, unless a handler of a signal has raised that, or
/// does so now. A signal is handled once, and a class that fails to say something fails again.
fn untold(py: Python<'_>, value: &Bound<'_, PyAny>, first: PyErr) -> PyResult<String> {
    let ends = |e: &PyErr| !e.is_instance_of::<PyException>(py);
    let same = |a: &PyErr, b: &PyErr| a.get_type(py).is(b.get_type(py));
    let second = match str_of(value) {
        Ok(_) => return Err(first),
        Err(e) if ends(&e) => return Err(e),
        Err(e) if same(&e, &first) => return Ok("<exception str() failed>".into()),
        Err(e) => e,
    };
    // One of the two is that of a handler.
    match str_of(value) {
        Err(e) if ends(&e) => Err(e),
        Err(e) if same(&e, &first) => Err(second),
        _ => Err(first),
    }
}

pub(super) struct Outside {
    function: Py<PyAny>,
    kept: Kept,
}

impl Outside {
    pub(super) fn new(function: Py<PyAny>, kept: &Kept) -> Arc<Outside> {
        let kept = kept.clone();
        Arc::new(Outside { function, kept })
    }

    /// Calls the function and reads what it returns. `SILENT` is for what goes wrong outside: it does not
    /// hide that the function returns something else than it should, nor what ends the program or the
    /// computation (`KeyboardInterrupt`, a token), also one that the function itself has started.
    fn call<T>(
        &self,
        args: impl for<'py> PyCallArgs<'py>,
        read: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>,
    ) -> core::Result<T> {
        let answer = cancel::program(|py| {
            let (e, ignorable) = match self.function.bind(py).call1(args) {
                Ok(answer) => match read(&answer) {
                    Ok(answer) => return Ok(Ok(answer)),
                    Err(e) => (e, false),
                },
                Err(e) => {
                    // (A token of a block inside the function is not one of those around it.)
                    let ignorable = e.is_instance_of::<PyException>(py)
                        && !e.is_instance_of::<exc::ComputationCancelledError>(py);
                    (e, ignorable)
                }
            };
            let (e, ignorable) = match cancel::check(py) {
                Ok(()) => (e, ignorable),
                Err(stopped) => (stopped, false),
            };
            let stopped = core::Error::Cancelled { timed_out: false };
            let (e, error) = match ignorable.then(|| told(py, &e)).transpose() {
                Ok(Some(what)) => {
                    let what = format!("the function raised {what}");
                    (e, core::Error::InvalidArgument(what))
                }
                Ok(None) => (e, stopped),
                Err(e) => (e, stopped),
            };
            self.kept.keep(error.clone(), e);
            Ok(Err(error))
        });
        answer.unwrap_or_else(|_| unreachable!("the exception is in the answer"))
    }
}

fn wrong(function: &str, expected: &str, got: &Bound<'_, PyAny>) -> PyErr {
    match got.get_type().name() {
        Ok(name) => PyTypeError::new_err(format!(
            "{function} must return {expected}, not {}",
            name.to_string_lossy()
        )),
        Err(e) => e,
    }
}

pub(super) fn service(outside: &Arc<Outside>) -> Service {
    let outside = outside.clone();
    Service::new(move |iri, text| {
        let (variables, rows) = outside.call((iri.as_str(), text), |answer| {
            let class = answer
                .py()
                .import("chronograph.sparql")?
                .getattr("Solutions")?;
            if !answer.is_instance(&class)? {
                return Err(wrong("service", "Solutions", answer));
            }
            let variables = answer.getattr("variables")?.extract()?;
            Ok((variables, super::id_rows(&answer.getattr("rows")?)?))
        })?;
        super::solutions(variables, rows)
    })
}

pub(super) fn loader(outside: &Arc<Outside>) -> Loader {
    enum Answer {
        Text(crate::rdf::RawDocument),
        Snapshot(core::Snapshot),
    }
    let outside = outside.clone();
    Loader::new(move |iri| {
        let answer = outside.call((iri.as_str(),), |answer| {
            if let Ok(snapshot) = answer.cast::<PySnapshot>() {
                return Ok(Answer::Snapshot(snapshot.get().inner.clone()));
            }
            match answer.cast::<PyTuple>() {
                Ok(pair) if pair.len() == 2 => {
                    let format: String = pair.get_item(1)?.extract()?;
                    let data = pair.get_item(0)?;
                    let document = crate::rdf::RawDocument::new(answer.py(), &data, &format)?;
                    Ok(Answer::Text(document))
                }
                _ => Err(wrong("load", "(data, format) or a Snapshot", answer)),
            }
        })?;
        let dataset = match answer {
            Answer::Snapshot(snapshot) => rdf::to_dataset(&snapshot),
            Answer::Text(document) => {
                let base = Some(iri.as_str());
                document.decoded().and_then(|document| {
                    document.read(|text, format| rdf::parse_dataset(text, format, base))
                })
            }
        };
        dataset.map(Document::Dataset).inspect_err(|e| {
            if matches!(e, core::Error::RdfSyntax { .. }) {
                outside.kept.keep(e.clone(), crate::to_py_err(e.clone()));
            }
        })
    })
}
