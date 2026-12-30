//! ``RepositoryServer``: a repository for other processes and machines.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use chronograph_core as core;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;

use super::seconds;
use crate::cancel::{self, Compute};
use crate::{PySnapshot, arg, cannot_pickle, exc, type_name};

/// Asks `check` whether ref `name` may move from `held` to `next`: `Err` with its reason if not. If it
/// fails instead, the interpreter reports that, and the server learns of it by a panic.
pub(super) fn ask(
    check: &Py<PyAny>,
    name: &str,
    held: Option<&core::Snapshot>,
    next: &core::Snapshot,
) -> Result<(), String> {
    // (A server thread can outlive the interpreter.)
    let answer = Python::try_attach(|py| {
        let check = check.bind(py);
        judge(check, name, held, next).map_err(|e| e.write_unraisable(py, Some(check)))
    });
    match answer {
        Some(Ok(judgment)) => judgment,
        // Without a message: the interpreter has written what there is to say.
        _ => std::panic::resume_unwind(Box::new("the check failed")),
    }
}

fn judge(
    check: &Bound<'_, PyAny>,
    name: &str,
    held: Option<&core::Snapshot>,
    next: &core::Snapshot,
) -> PyResult<Result<(), String>> {
    let py = check.py();
    let snapshot = |of: &core::Snapshot| PySnapshot::from(of.clone());
    let silent = || Err("the check of the server gives no reason".to_string());
    match check.call1((name, held.map(snapshot), snapshot(next))) {
        Ok(answer) if answer.is_none() => Ok(Ok(())),
        Ok(answer) => match answer.extract::<bool>() {
            Ok(true) => Ok(Ok(())),
            Ok(false) => Ok(silent()),
            Err(_) => Err(PyTypeError::new_err(format!(
                "the check must raise, or return a bool or None, not {}",
                type_name(&answer)
            ))),
        },
        Err(e) if rejects(py, &e) => {
            let reason = e.value(py).str()?.to_string_lossy().into_owned();
            Ok(if reason.trim().is_empty() {
                silent()
            } else {
                Err(reason)
            })
        }
        Err(e) => Err(e),
    }
}

/// Whether an exception of a check is a judgment of the graph. Those of the library that tell of files, of a
/// limit or of a cancellation are none: the check has not come to its end.
fn rejects(py: Python<'_>, e: &PyErr) -> bool {
    (e.is_instance_of::<PyValueError>(py) || e.is_instance_of::<exc::ChronographError>(py))
        && !e.is_instance_of::<exc::RepositoryError>(py)
        && !e.is_instance_of::<exc::LimitExceededError>(py)
        && !e.is_instance_of::<exc::ComputationCancelledError>(py)
}

/// A running ``Repository.serve`` server. ``url`` is what clients pass to
/// ``RemoteRepository``; ``stop()``, leaving a ``with`` block, or garbage collection stops it
/// (requests in progress complete on their own threads), and ``drain()`` stops it and waits for
/// the requests in progress. ``wait()`` blocks until another thread stops it, so a program whose
/// only job is to serve can end with ``server.wait()`` (Ctrl+C interrupts it) followed by
/// ``server.drain()``.
#[pyclass(name = "RepositoryServer", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRepositoryServer {
    pub(super) server: Mutex<Option<core::RepositoryServer>>,
    pub(super) url: String,
    pub(super) address: (String, u16),
}

impl PyRepositoryServer {
    fn is_running(&self) -> bool {
        self.server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }
}

#[pymethods]
impl PyRepositoryServer {
    /// ``http://host:port`` of the server (the loopback address if it listens on every
    /// interface).
    #[getter]
    fn url(&self) -> &str {
        &self.url
    }

    /// The bound ``(host, port)``.
    #[getter]
    fn address(&self) -> (String, u16) {
        self.address.clone()
    }

    /// Whether the server is still accepting connections.
    #[getter]
    fn running(&self) -> bool {
        self.is_running()
    }

    /// Stops accepting connections (idempotent). Requests in progress complete on their own
    /// threads; see ``drain`` to wait for them.
    fn stop(&self, py: Python<'_>) {
        let server = self
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(server) = server {
            py.detach(move || server.stop());
        }
    }

    /// Stops gracefully, for example before the process exits: stops accepting connections,
    /// refuses the requests that are not being executed yet (clients retry them; idle
    /// connections are closed and not waited for), and waits up to ``timeout`` seconds for the
    /// requests being executed to complete, with their replies, ref updates and lock files.
    /// Returns whether they all completed in time. A server stopped already (by ``stop()``,
    /// which does not wait) returns True at once. Ctrl+C ends the wait and leaves the server
    /// stopped.
    #[pyo3(signature = (timeout = 30.0))]
    fn drain(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::timeout)] timeout: f64,
    ) -> PyResult<bool> {
        let timeout = seconds("timeout", timeout, false)?;
        cancel::check(py)?;
        let server = self
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match server {
            Some(server) => py.compute(move || server.drain(timeout)),
            None => Ok(true),
        }
    }

    /// Blocks until the server is stopped (by another thread), or for at most ``timeout``
    /// seconds. Returns whether it stopped.
    #[pyo3(signature = (timeout = None))]
    fn wait(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::timeout)] timeout: Option<f64>,
    ) -> PyResult<bool> {
        // A deadline beyond what `Instant` can represent means no deadline.
        let deadline = match timeout {
            Some(t) => Instant::now().checked_add(seconds("timeout", t, false)?),
            None => None,
        };
        loop {
            cancel::check(py)?;
            if !self.is_running() {
                return Ok(true);
            }
            let pause = match deadline {
                Some(d) => {
                    let left = d.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(false);
                    }
                    left.min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };
            py.detach(move || std::thread::sleep(pause));
        }
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (exc_type, exc_value, traceback))]
    fn __exit__(
        &self,
        py: Python<'_>,
        exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> bool {
        let _ = (exc_type, exc_value, traceback);
        self.stop(py);
        false
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __repr__(&self) -> String {
        let state = if self.is_running() {
            "running"
        } else {
            "stopped"
        };
        format!("RepositoryServer({:?}, {state})", self.url)
    }
}
