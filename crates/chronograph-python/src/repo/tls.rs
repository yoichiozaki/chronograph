//! Connections with TLS, which the modules ``socket`` and ``ssl`` of Python make.

use std::io::{self, Read, Write};
use std::time::Duration;

use chronograph_core as core;
use core::{Connection, Connector};
use pyo3::exceptions::{
    PyBlockingIOError, PyBrokenPipeError, PyConnectionAbortedError, PyConnectionRefusedError,
    PyConnectionResetError, PyOSError, PyTimeoutError, PyTypeError,
};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::cancel;
use crate::type_name;

/// The most bytes that one call of Python moves.
const PIECE: usize = 64 << 10;

/// Opens connections with an ``ssl.SSLContext``.
pub(super) struct Tls {
    context: Py<PyAny>,
}

impl Tls {
    /// With ``context``, or with one that checks the certificate and the name of the server.
    pub(super) fn new(py: Python<'_>, context: Option<&Bound<'_, PyAny>>) -> PyResult<Tls> {
        let ssl = py.import("ssl")?;
        let context = match context {
            None => ssl.call_method0("create_default_context")?,
            Some(context) if context.is_instance(&ssl.getattr("SSLContext")?)? => context.clone(),
            Some(other) => {
                return Err(PyTypeError::new_err(format!(
                    "context must be an ssl.SSLContext, not {}",
                    type_name(other)
                )));
            }
        };
        Ok(Tls {
            context: context.unbind(),
        })
    }
}

impl Connector for Tls {
    fn connect(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>> {
        attached(|py| {
            let socket = py
                .import("socket")?
                .call_method1("create_connection", ((host, port), limit(timeout)))?;
            // Certificates have no dot behind the name, which only tells resolvers that it is complete.
            let name = host.strip_suffix('.').unwrap_or(host);
            let options = PyDict::new(py);
            options.set_item("server_hostname", name)?;
            // An answer that is cut off must not look complete.
            options.set_item("suppress_ragged_eofs", false)?;
            let wrapped =
                self.context
                    .bind(py)
                    .call_method("wrap_socket", (&socket,), Some(&options));
            let secure = match wrapped {
                Ok(secure) => secure,
                Err(e) => {
                    socket.call_method0("close")?;
                    return Err(e);
                }
            };
            // If the other side is gone already, `wrap_socket` returns without a handshake.
            if secure.call_method0("version")?.is_none() {
                secure.call_method0("close")?;
                return Err(PyConnectionResetError::new_err(
                    "the connection was closed before the TLS handshake",
                ));
            }
            Ok(Box::new(Secure {
                socket: Some(secure.unbind()),
                wait: None,
            }) as Box<dyn Connection>)
        })
    }
}

/// A connected ``ssl.SSLSocket``.
struct Secure {
    /// Taken when it is closed.
    socket: Option<Py<PyAny>>,
    /// The time limit of the socket.
    wait: Option<Duration>,
}

impl Secure {
    fn with<T>(&self, f: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>) -> io::Result<T> {
        attached(|py| match &self.socket {
            Some(socket) => f(socket.bind(py)),
            None => Err(PyOSError::new_err("the connection is closed")),
        })
    }
}

impl Connection for Secure {
    fn set_wait(&mut self, wait: Duration) -> io::Result<()> {
        if self.wait != Some(wait) {
            self.with(|socket| socket.call_method1("settimeout", (limit(wait),)).map(drop))?;
            self.wait = Some(wait);
        }
        Ok(())
    }
}

impl Read for Secure {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(PIECE);
        self.with(|socket| {
            let data = socket.call_method1("recv", (most,))?;
            let data = data.cast::<PyBytes>()?.as_bytes();
            buf[..data.len()].copy_from_slice(data);
            Ok(data.len())
        })
    }
}

impl Write for Secure {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let piece = &buf[..buf.len().min(PIECE)];
        self.with(|socket| {
            let data = PyBytes::new(socket.py(), piece);
            socket.call_method1("send", (data,))?.extract()
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Secure {
    fn drop(&mut self) {
        if let Some(socket) = self.socket.take() {
            // The answer has been read, or nobody wants it any more.
            let _ = attached(|py| socket.bind(py).call_method0("close").map(drop));
        }
    }
}

/// Seconds for ``settimeout``, which refuses very long times.
fn limit(wait: Duration) -> f64 {
    wait.as_secs_f64().min(1e6)
}

/// Runs code of Python in the middle of a computation. It can run signal handlers, too.
fn attached<T>(f: impl FnOnce(Python<'_>) -> PyResult<T>) -> io::Result<T> {
    let run = |py: Python<'_>| f(py).map_err(|e| failure(py, e));
    core::cancel::shield(|| Python::try_attach(run))
        .unwrap_or_else(|| Err(io::Error::other("the interpreter is shutting down")))
}

/// The error of the library for an exception of ``socket`` and ``ssl``.
fn failure(py: Python<'_>, e: PyErr) -> io::Error {
    let is_ssl = |names: &[&str]| {
        let Ok(ssl) = py.import("ssl") else {
            return false;
        };
        names
            .iter()
            .any(|name| matches!(ssl.getattr(*name), Ok(class) if e.is_instance(py, &class)))
    };
    let kind = if is_ssl(&["SSLWantReadError", "SSLWantWriteError"])
        || e.is_instance_of::<PyBlockingIOError>(py)
    {
        io::ErrorKind::WouldBlock
    } else if is_ssl(&["SSLEOFError", "SSLZeroReturnError"]) {
        io::ErrorKind::UnexpectedEof
    } else if e.is_instance_of::<PyConnectionResetError>(py) {
        io::ErrorKind::ConnectionReset
    } else if e.is_instance_of::<PyConnectionAbortedError>(py) {
        io::ErrorKind::ConnectionAborted
    } else if e.is_instance_of::<PyConnectionRefusedError>(py) {
        io::ErrorKind::ConnectionRefused
    } else if e.is_instance_of::<PyBrokenPipeError>(py) {
        io::ErrorKind::BrokenPipe
    } else {
        let known = e.is_instance_of::<PyOSError>(py)
            && (is_ssl(&["SSLError"])
                || e.value(py)
                    .getattr("errno")
                    .is_ok_and(|errno| !errno.is_none()));
        // The main thread never lets a socket wait. So anything else there, a TimeoutError without a
        // number included, comes from the handler of a signal: it ends the whole call.
        let e = if known {
            e
        } else {
            match cancel::raised(py, e) {
                Some(e) => e,
                None => return io::ErrorKind::WouldBlock.into(),
            }
        };
        let kind = if e.is_instance_of::<PyTimeoutError>(py) {
            io::ErrorKind::TimedOut
        } else {
            io::ErrorKind::Other
        };
        return io::Error::new(kind, e.value(py).to_string());
    };
    io::Error::new(kind, e.value(py).to_string())
}
