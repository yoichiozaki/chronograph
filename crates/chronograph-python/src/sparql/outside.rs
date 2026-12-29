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

use crate::{PySnapshot, cancel};

pub(super) struct Outside {
    function: Py<PyAny>,
    /// The last exception of the function, and the error that stands for it in the core.
    exception: Mutex<Option<(core::Error, PyErr)>>,
}

impl Outside {
    pub(super) fn new(function: Py<PyAny>) -> Arc<Outside> {
        Arc::new(Outside {
            function,
            exception: Mutex::new(None),
        })
    }

    /// Calls the function and reads what it returns. `SILENT` is for what goes wrong outside: it does not
    /// hide that the function returns something else than it should, nor what ends the program or the
    /// computation (`KeyboardInterrupt`, a token).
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
                    let ignorable = e.is_instance_of::<PyException>(py);
                    (e, ignorable)
                }
            };
            let (e, ignorable) = match cancel::check(py) {
                Ok(()) => (e, ignorable),
                Err(stopped) => (stopped, false),
            };
            let error = if ignorable {
                core::Error::InvalidArgument(format!("the function raised {e}"))
            } else {
                core::Error::Cancelled { timed_out: false }
            };
            self.keep(error.clone(), e);
            Ok(Err(error))
        });
        answer.unwrap_or_else(|_| unreachable!("the exception is in the answer"))
    }

    fn keep(&self, error: core::Error, exception: PyErr) {
        let mut kept = self
            .exception
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let before = kept.replace((error, exception));
        // (Letting go of an exception can run code of the program.)
        drop(kept);
        drop(before);
    }
}

/// The exception for an error of a call that had `outside`: that of the function if it is the reason.
pub(super) fn raised(
    outside: Option<&Outside>,
    e: core::Error,
    other: impl FnOnce(core::Error) -> PyErr,
) -> PyErr {
    let kept = outside.and_then(|outside| {
        let mut kept = outside
            .exception
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        kept.take()
    });
    match kept {
        Some((error, exception)) if error == e => exception,
        _ => other(e),
    }
}

fn wrong(function: &str, expected: &str, got: &Bound<'_, PyAny>) -> PyErr {
    match got.get_type().name() {
        Ok(name) => PyTypeError::new_err(format!("{function} must return {expected}, not {name}")),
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
        Text(crate::rdf::Document),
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
                    let document = crate::rdf::Document::new(answer.py(), &data, &format)?;
                    Ok(Answer::Text(document))
                }
                _ => Err(wrong("load", "(data, format) or a Snapshot", answer)),
            }
        })?;
        let dataset = match answer {
            Answer::Snapshot(snapshot) => rdf::to_dataset(&snapshot),
            Answer::Text(document) => {
                let base = Some(iri.as_str());
                document.read(|text, format| rdf::parse_dataset(text, format, base))
            }
        };
        dataset.map(Document::Dataset).inspect_err(|e| {
            if matches!(e, core::Error::RdfSyntax { .. }) {
                outside.keep(e.clone(), crate::rdf::rdf_err(e.clone()));
            }
        })
    })
}
