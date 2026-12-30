//! ``RepositoryServer``: a repository for other processes and machines.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chronograph_core as core;
use pyo3::exceptions::PyValueError;
use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::prelude::*;
use pyo3::types::{PyString, PyWeakrefMethods, PyWeakrefReference};

use super::{accepts, seconds};
use crate::cancel::{self, Compute};
use crate::ending;
use crate::{PySnapshot, arg, cannot_pickle, exc};

/// What a client pushes to a server: the argument of the ``check`` of ``Repository.serve``.
#[pyclass(name = "Push", module = "chronograph", frozen)]
pub(crate) struct PyPush {
    /// The name of the ref.
    #[pyo3(get)]
    name: String,
    /// The Snapshot that the ref holds, or None for a new ref.
    #[pyo3(get)]
    held: Option<Py<PySnapshot>>,
    /// The Snapshot that the ref would hold.
    #[pyo3(get)]
    pushed: Py<PySnapshot>,
    /// Whose token the client has used: a name in ``tokens``, or None for one that has no name.
    #[pyo3(get)]
    user: Option<String>,
}

impl PyPush {
    fn new(py: Python<'_>, push: &core::Push<'_>) -> PyResult<PyPush> {
        let snapshot = |of: &core::Snapshot| Py::new(py, PySnapshot::from(of.clone()));
        Ok(PyPush {
            name: push.name.to_owned(),
            held: push.held.map(snapshot).transpose()?,
            pushed: snapshot(push.pushed)?,
            user: push.user.map(str::to_owned),
        })
    }
}

#[pymethods]
impl PyPush {
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.held)?;
        visit.call(&self.pushed)
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    /// With the commit IDs in place of the graphs.
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let quoted = |text: &String| Ok::<_, PyErr>(PyString::new(py, text).repr()?.to_string());
        let id = |of: &Py<PySnapshot>| format!("<commit {}>", of.get().inner.commit_id());
        let none = || "None".to_owned();
        Ok(format!(
            "Push(name={}, held={}, pushed={}, user={})",
            quoted(&self.name)?,
            self.held.as_ref().map_or_else(none, id),
            id(&self.pushed),
            self.user
                .as_ref()
                .map(quoted)
                .transpose()?
                .unwrap_or_else(none),
        ))
    }
}

/// The function that a server asks. The `PyRepositoryServer` owns it, and the garbage collector sees that: so a
/// server that only its own check refers to is garbage.
#[pyclass(name = "_ServerCheck", module = "chronograph", frozen, weakref)]
pub(super) struct ServerCheck {
    function: Py<PyAny>,
}

#[pymethods]
impl ServerCheck {
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.function)
    }
}

/// What the threads of a server know of its [`ServerCheck`].
pub(super) struct CheckLink {
    weak: Py<PyWeakrefReference>,
    /// Set when the server is stopped: requests in progress still need the check, and the server object may
    /// go before they end.
    kept: OnceLock<Py<ServerCheck>>,
}

impl CheckLink {
    pub(super) fn new(
        py: Python<'_>,
        function: Py<PyAny>,
    ) -> PyResult<(Py<ServerCheck>, Arc<CheckLink>)> {
        let check = Bound::new(py, ServerCheck { function })?;
        let link = CheckLink {
            weak: PyWeakrefReference::new(&check)?.unbind(),
            kept: OnceLock::new(),
        };
        Ok((check.unbind(), Arc::new(link)))
    }

    fn function<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyAny>> {
        let check = match self.kept.get() {
            Some(check) => check.bind(py).clone(),
            None => self.weak.bind(py).upgrade_as().ok().flatten()?,
        };
        Some(check.get().function.bind(py).clone())
    }

    /// Asks the check whether a ref may move as `push` says: `Err` with its reason if not. If it fails
    /// instead, the interpreter reports that, and the server learns of it by a panic.
    pub(super) fn ask(&self, push: &core::Push<'_>) -> Result<(), String> {
        // (A server thread can outlive the interpreter, and the server object.)
        let answer = ending::visit(|py| {
            let check = self.function(py).ok_or(())?;
            judge(&check, push).map_err(|e| e.write_unraisable(py, Some(&check)))
        });
        match answer {
            Some(Ok(judgment)) => judgment,
            // Without a message: the interpreter has written what there is to say.
            _ => std::panic::resume_unwind(Box::new("the check failed")),
        }
    }
}

fn judge(check: &Bound<'_, PyAny>, push: &core::Push<'_>) -> PyResult<Result<(), String>> {
    let py = check.py();
    let silent = || Err("the check of the server gives no reason".to_string());
    match accepts(check, PyPush::new(py, push)?) {
        Ok(true) => Ok(Ok(())),
        Ok(false) => Ok(silent()),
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

/// Whether an exception of a check is a judgment of the graph. Those of the library that tell of a repository, of
/// files, of a limit or of a cancellation are none: the check has not come to its end.
fn rejects(py: Python<'_>, e: &PyErr) -> bool {
    (e.is_instance_of::<PyValueError>(py) || e.is_instance_of::<exc::ChronographError>(py))
        && !e.is_instance_of::<exc::RepositoryError>(py)
        && !e.is_instance_of::<exc::SnapshotFormatError>(py)
        && !e.is_instance_of::<exc::CommitNotFoundError>(py)
        && !e.is_instance_of::<exc::RefNotFoundError>(py)
        && !e.is_instance_of::<exc::LimitExceededError>(py)
        && !e.is_instance_of::<exc::ComputationCancelledError>(py)
}

/// A running ``Repository.serve`` server. ``url`` is what clients pass to
/// ``RemoteRepository``; ``stop()``, leaving a ``with`` block, or garbage collection stops it
/// (requests in progress complete on their own threads, but a push that has yet to be checked fails
/// after a garbage collection), and ``drain()`` stops it and waits for the requests in progress. ``wait()`` blocks until another thread stops it, so a program whose
/// only job is to serve can end with ``server.wait()`` (Ctrl+C interrupts it) followed by
/// ``server.drain()``.
#[pyclass(name = "RepositoryServer", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRepositoryServer {
    server: Mutex<Option<Running>>,
    url: String,
    address: (String, u16),
    check: Option<Py<ServerCheck>>,
}

/// The servers with a check, for the end of the process.
static CHECKED: Mutex<Vec<Py<PyWeakrefReference>>> = Mutex::new(Vec::new());
/// How long the end of the process waits for the replies of a server, once no check is running.
const LAST_REPLIES: f64 = 5.0;

/// Remembers a server with a check for [`end_servers`].
pub(super) fn remember(server: &Bound<'_, PyRepositoryServer>) -> PyResult<()> {
    let py = server.py();
    let new = PyWeakrefReference::new(server)?.unbind();
    let mut checked = CHECKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    checked.retain(|server| server.bind(py).upgrade().is_some());
    checked.push(new);
    Ok(())
}

/// Stops the servers with a check, and lets them complete what they are executing.
pub(crate) fn end_servers(py: Python<'_>) -> PyResult<()> {
    let checked = std::mem::take(
        &mut *CHECKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for server in checked {
        if let Some(server) = server.bind(py).upgrade_as::<PyRepositoryServer>()? {
            server.get().drain(py, LAST_REPLIES)?;
        }
    }
    Ok(())
}

struct Running {
    server: core::RepositoryServer,
    link: Option<Arc<CheckLink>>,
}

impl PyRepositoryServer {
    pub(super) fn new(
        server: core::RepositoryServer,
        check: Option<(Py<ServerCheck>, Arc<CheckLink>)>,
    ) -> PyRepositoryServer {
        let address = server.local_addr();
        let (check, link) = check.unzip();
        PyRepositoryServer {
            url: server.url(),
            address: (address.ip().to_string(), address.port()),
            server: Mutex::new(Some(Running { server, link })),
            check,
        }
    }

    /// The server, if it runs. From now on, its threads own the check.
    fn take(&self, py: Python<'_>) -> Option<core::RepositoryServer> {
        let running = self
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        if let (Some(link), Some(check)) = (running.link, &self.check) {
            let _ = link.kept.set(check.clone_ref(py));
        }
        Some(running.server)
    }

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

    /// Stops accepting connections and closes idle ones (idempotent). Requests in progress complete on their own
    /// threads; see ``drain`` to wait for them.
    fn stop(&self, py: Python<'_>) {
        if let Some(server) = self.take(py) {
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
        match self.take(py) {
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

    /// Without a ``__clear__``: a cycle through the check is broken at the other objects in it.
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.check)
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
