//! ``RemoteRepository``: a repository that another process serves.

use chronograph_core as core;
use core::Remote;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use super::{commit_id_in, seconds};
use crate::cancel::Compute;
use crate::{IntoPyResult, arg};

/// A repository served by ``Repository.serve``, reached over HTTP:
/// ``RemoteRepository("http://host:port", token=...)``. Pass it to ``Repository.push``,
/// ``fetch``, ``pull`` and ``clone_from`` like a local Repository. ``url`` is
/// ``http://host[:port][/prefix]`` (port 80 by default, IPv6 hosts in brackets; no ``https``:
/// put a TLS-terminating proxy or an SSH tunnel in front of the server). ``token`` is sent with
/// every request; ``timeout`` (seconds) is how long a request waits for the server, all pauses
/// together (every KiB moved earns a second of it back, so large transfers may take longer, but
/// a server that sends a byte now and then cannot hold a client). Network
/// failures, a wrong token and unexpected replies raise RepositoryError; the errors the server
/// reports (NotFastForwardError, CommitNotFoundError, ...) are raised as such. Creating one
/// does not connect. Pickles with its URL, token and timeout; the token is in the pickle in plain
/// text, so keep it as secret as the token itself.
#[pyclass(name = "RemoteRepository", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRemoteRepository {
    pub(super) inner: core::RemoteRepository,
    pub(super) token: Option<String>,
    pub(super) timeout: f64,
}

#[pymethods]
impl PyRemoteRepository {
    #[new]
    #[pyo3(signature = (url, *, token = None, timeout = 30.0))]
    fn new(
        url: &str,
        token: Option<String>,
        #[pyo3(from_py_with = arg::timeout)] timeout: f64,
    ) -> PyResult<Self> {
        let duration = seconds("timeout", timeout, true)?;
        let mut inner = core::RemoteRepository::new(url)
            .py()?
            .with_timeout(duration);
        if let Some(t) = &token {
            inner = inner.with_token(t.clone()).py()?;
        }
        Ok(PyRemoteRepository {
            inner,
            token,
            timeout,
        })
    }

    /// The URL (without the token).
    #[getter]
    fn url(&self) -> String {
        self.inner.url()
    }

    /// Seconds a request waits for the server (see the class documentation).
    #[getter]
    fn timeout(&self) -> f64 {
        self.timeout
    }

    /// ``{ref name: commit ID}`` for every ref of the remote repository, sorted by name.
    fn refs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let remote = &self.inner;
        let refs = py.compute(move || remote.remote_refs()).py()?;
        let out = PyDict::new(py);
        for (name, id) in refs {
            out.set_item(name, id.to_string())?;
        }
        Ok(out)
    }

    /// The commit ID the remote ref ``name`` points to, None if there is no such ref.
    fn get_ref(&self, py: Python<'_>, name: &str) -> PyResult<Option<String>> {
        let remote = &self.inner;
        Ok(py
            .compute(move || remote.remote_ref(name))
            .py()?
            .map(|id| id.to_string()))
    }

    /// Whether commit ``commit_id`` (and therefore its whole history) is stored in the remote
    /// repository. The server looks at its disk for every question.
    fn __contains__(&self, py: Python<'_>, commit_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Some(id) = commit_id_in(commit_id)? else {
            return Ok(false);
        };
        let remote = &self.inner;
        Ok(py.compute(move || remote.remote_has(&[id])).py()? == [true])
    }

    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<ReducedRemote<'py>> {
        let reopen = py
            .import("chronograph._native")?
            .getattr("_open_remote_repository")?;
        Ok((reopen, (self.inner.url(), self.token.clone(), self.timeout)))
    }

    fn __repr__(&self) -> String {
        format!("RemoteRepository({:?})", self.inner.url())
    }
}

/// `(reopen, (url, token, timeout))` for pickling.
type ReducedRemote<'py> = (Bound<'py, PyAny>, (String, Option<String>, f64));

/// Recreates a pickled RemoteRepository.
#[pyfunction]
pub(crate) fn _open_remote_repository(
    url: &str,
    token: Option<String>,
    #[pyo3(from_py_with = arg::timeout)] timeout: f64,
) -> PyResult<PyRemoteRepository> {
    PyRemoteRepository::new(url, token, timeout)
}
