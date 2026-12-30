//! ``RemoteRepository``: a repository that another process serves.

use chronograph_core as core;
use core::Remote;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};

use super::tls::Tls;
use super::{commit_id_in, seconds};
use crate::cancel::Compute;
use crate::{IntoPyResult, arg};

/// A repository served by ``Repository.serve``, reached over HTTP:
/// ``RemoteRepository("http://host:port", token=...)``. Pass it to ``Repository.push``,
/// ``fetch``, ``pull`` and ``clone_from`` like a local Repository. ``url`` is
/// ``http://host[:port][/prefix]`` (port 80 by default, IPv6 hosts in brackets) or
/// ``https://host[:port][/prefix]`` (port 443 by default) for a server behind a proxy that
/// terminates TLS. ``context`` is the ``ssl.SSLContext`` for ``https``; the default,
/// ``ssl.create_default_context()``, checks the certificate and the name of the server before
/// anything is sent. With an ``http`` URL it raises InvalidValueError. ``token`` is sent with
/// every request; ``timeout`` (seconds) is how long a request waits for the server, all pauses
/// together, after as long at most for the connection and as long for the TLS handshake (every KiB moved earns a second of it back, so large transfers may take longer, but
/// a server that sends a byte now and then cannot hold a client). Network
/// failures, a wrong token and unexpected replies raise RepositoryError; the errors the server
/// reports (NotFastForwardError, CommitNotFoundError, ...) are raised as such. A certificate
/// that is refused is a RepositoryError, too, with the reason. Creating one
/// does not connect. The connection of a request stays open for the next one within 10 seconds, until the
/// object goes; at most four wait at a time. A copy has the same ``context`` and connections of its own. Pickles with its URL, token and timeout; the token is in the pickle in plain
/// text, so keep it as secret as the token itself. With a ``context``, it cannot be pickled.
#[pyclass(name = "RemoteRepository", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRemoteRepository {
    pub(super) inner: core::RemoteRepository,
    pub(super) token: Option<String>,
    pub(super) timeout: f64,
    context: Option<Py<PyAny>>,
}

#[pymethods]
impl PyRemoteRepository {
    #[new]
    #[pyo3(signature = (url, *, token = None, timeout = 30.0, context = None))]
    fn new(
        py: Python<'_>,
        url: &str,
        token: Option<String>,
        #[pyo3(from_py_with = arg::timeout)] timeout: f64,
        context: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let duration = seconds("timeout", timeout, true)?;
        let inner = if url.starts_with("https://") {
            core::RemoteRepository::with_connector(url, Tls::new(py, context.as_ref())?)
        } else if context.is_some() {
            Err(core::Error::InvalidArgument(format!(
                "context is for https:// URLs, not for {url:?}"
            )))
        } else {
            core::RemoteRepository::new(url)
        };
        let mut inner = inner.py()?.with_timeout(duration);
        if let Some(t) = &token {
            inner = inner.with_token(t.clone()).py()?;
        }
        Ok(PyRemoteRepository {
            inner,
            token,
            timeout,
            context: context.map(Bound::unbind),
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
        let (url, token) = (self.inner.url(), self.token.clone());
        let arguments = match &self.context {
            None => (url, token, self.timeout).into_pyobject(py)?,
            // Enough for a copy; pickle says that it cannot save the context.
            Some(context) => (url, token, self.timeout, context).into_pyobject(py)?,
        };
        Ok((reopen, arguments))
    }

    /// Another one with the same settings and connections of its own.
    fn __copy__(&self, py: Python<'_>) -> PyResult<Self> {
        let context = self
            .context
            .as_ref()
            .map(|context| context.bind(py).clone());
        Self::new(
            py,
            &self.inner.url(),
            self.token.clone(),
            self.timeout,
            context,
        )
    }

    /// The same as a copy: the ``context`` can be shared.
    fn __deepcopy__(&self, py: Python<'_>, _memo: &Bound<'_, PyAny>) -> PyResult<Self> {
        self.__copy__(py)
    }

    fn __repr__(&self) -> String {
        format!("RemoteRepository({:?})", self.inner.url())
    }
}

/// `(reopen, (url, token, timeout[, context]))` for pickling.
type ReducedRemote<'py> = (Bound<'py, PyAny>, Bound<'py, PyTuple>);

/// Recreates a pickled RemoteRepository.
#[pyfunction]
#[pyo3(signature = (url, token, timeout, context = None))]
pub(crate) fn _open_remote_repository(
    py: Python<'_>,
    url: &str,
    token: Option<String>,
    #[pyo3(from_py_with = arg::timeout)] timeout: f64,
    context: Option<Bound<'_, PyAny>>,
) -> PyResult<PyRemoteRepository> {
    PyRemoteRepository::new(py, url, token, timeout, context)
}
