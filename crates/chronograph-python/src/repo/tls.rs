//! Connections with TLS, which the modules ``socket`` and ``ssl`` of Python make.

use std::convert::Infallible;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use chronograph_core as core;
use core::{Connection, Connector, TcpConnector};
use pyo3::exceptions::{PyOSError, PyTimeoutError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::cancel;
use crate::ending;
use crate::{str_of, type_name};

/// The most bytes that one call of Python moves.
const PIECE: usize = 64 << 10;
/// The longest that one call of Python waits for the other side: the end of the process waits for that call.
const SLICE: Duration = Duration::from_millis(100);

/// Opens connections with an ``ssl.SSLContext``.
pub(super) struct Tls {
    context: Py<PyAny>,
    /// See [`Secure`].
    close: Py<PyAny>,
    tcp: TcpConnector,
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
            close: py
                .import("socket")?
                .getattr("SocketType")?
                .getattr("close")?
                .unbind(),
            tcp: TcpConnector::new(),
        })
    }
}

impl Connector for Tls {
    fn connect(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>> {
        // An exception that is to end the call goes along with the error: this can be a thread of its own.
        self.open(host, port, timeout)
            .map_err(|e| cancel::raised().map_or(e, io::Error::other))
    }

    fn failed(&self, error: io::Error) -> io::Error {
        match error.downcast::<PyErr>() {
            Ok(raised) => {
                let Err(error) = attached::<Infallible>(|_| Err(raised));
                error
            }
            Err(error) => error,
        }
    }
}

impl Tls {
    fn open(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>> {
        // Without the interpreter, so that the end of the process does not wait for an address that is silent.
        let (stream, family) = self.tcp.open_with((host, port), |address| {
            let stream = TcpStream::connect_timeout(&address, timeout)?;
            // (Without it, requests only take longer.)
            let _ = stream.set_nodelay(true);
            let family = if address.is_ipv6() {
                "AF_INET6"
            } else {
                "AF_INET"
            };
            Ok((stream, family))
        })?;
        let (secure, close) = attached(|py| {
            let socket = adopt(py, stream, family)?;
            // Certificates have no dot behind the name, which only tells resolvers that it is complete.
            let name = host.strip_suffix('.').unwrap_or(host);
            let options = PyDict::new(py);
            options.set_item("server_hostname", name)?;
            // An answer that is cut off must not look complete.
            options.set_item("suppress_ragged_eofs", false)?;
            options.set_item("do_handshake_on_connect", false)?;
            let context = self.context.bind(py);
            match context.call_method("wrap_socket", (&socket,), Some(&options)) {
                Ok(secure) => Ok((secure.unbind(), self.close.clone_ref(py))),
                Err(e) => {
                    socket.call_method0("close")?;
                    Err(e)
                }
            }
        })
        .map_err(gone)?;
        let mut secure = Secure {
            socket: Some(secure),
            close,
            wait: timeout,
            slice: None,
        };
        secure
            .patiently(|socket| socket.call_method0("do_handshake").map(drop))
            .map_err(|e| match e.kind() {
                // The time was over between two slices.
                io::ErrorKind::WouldBlock => {
                    io::Error::new(io::ErrorKind::TimedOut, "the TLS handshake timed out")
                }
                _ => gone(e),
            })?;
        Ok(Box::new(secure))
    }
}

/// The error for a connection that the other side has closed or reset before the handshake: then it has no name any
/// more, or, on macOS, no options.
fn gone(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::NotConnected | io::ErrorKind::InvalidInput => {
            let why = "the connection was closed before the TLS handshake";
            io::Error::new(io::ErrorKind::ConnectionReset, why)
        }
        _ => e,
    }
}

/// `stream` as a ``socket.socket``, which closes it.
fn adopt<'py>(py: Python<'py>, stream: TcpStream, family: &str) -> PyResult<Bound<'py, PyAny>> {
    let module = py.import("socket")?;
    let options = PyDict::new(py);
    // All three are given: to ask the system for them is an error on macOS if the connection has been reset.
    options.set_item("family", module.getattr(family)?)?;
    options.set_item("type", module.getattr("SOCK_STREAM")?)?;
    options.set_item("proto", module.getattr("IPPROTO_TCP")?)?;
    // (If the new object fails to take it, for example because a hook forbids sockets, it stays open.)
    #[cfg(unix)]
    let handle = std::os::fd::IntoRawFd::into_raw_fd(stream);
    #[cfg(windows)]
    let handle = std::os::windows::io::IntoRawSocket::into_raw_socket(stream);
    options.set_item("fileno", handle)?;
    module.getattr("socket")?.call((), Some(&options))
}

/// A connected ``ssl.SSLSocket``.
struct Secure {
    /// Taken when it is closed.
    socket: Option<Py<PyAny>>,
    /// The method ``close`` of the base class. It runs no code of Python, and so no signal handler, and is there also
    /// when the modules are not any more.
    close: Py<PyAny>,
    /// How long a call may wait.
    wait: Duration,
    /// The time limit of the socket.
    slice: Option<Duration>,
}

impl Secure {
    /// Calls `f` until the other side is ready for it, or the time is over.
    fn patiently<T>(
        &mut self,
        mut f: impl FnMut(&Bound<'_, PyAny>) -> PyResult<T>,
    ) -> io::Result<T> {
        let begin = Instant::now();
        loop {
            let slice = self.wait.saturating_sub(begin.elapsed()).min(SLICE);
            let closed = || io::Error::other("the connection is closed");
            let socket = self.socket.as_ref().ok_or_else(closed)?;
            let result = attached(|py| {
                let socket = socket.bind(py);
                if self.slice != Some(slice) {
                    socket.call_method1("settimeout", (slice.as_secs_f64(),))?;
                }
                f(socket)
            });
            self.slice = Some(slice);
            match result {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) && begin.elapsed() < self.wait => {}
                done => return done,
            }
        }
    }
}

impl Connection for Secure {
    fn set_wait(&mut self, wait: Duration) -> io::Result<()> {
        self.wait = wait;
        Ok(())
    }
}

impl Read for Secure {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(PIECE);
        self.patiently(|socket| {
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
        self.patiently(|socket| {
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
            // The answer has been read, or nobody wants it any more. The last reference to a connection that is kept can
            // go anywhere, also at the end of the interpreter or while an exception is on its way.
            ending::visit(|py| {
                let raised = PyErr::take(py);
                let _ = self.close.call1(py, (socket,));
                if let Some(raised) = raised {
                    raised.restore(py);
                }
            });
        }
    }
}

/// Runs code of Python in the middle of a computation. It can run signal handlers, too.
fn attached<T>(f: impl FnOnce(Python<'_>) -> PyResult<T>) -> io::Result<T> {
    let run = |py: Python<'_>| f(py).map_err(|e| failure(py, e));
    core::cancel::shield(|| ending::visit(run))
        .unwrap_or_else(|| Err(io::Error::other("the interpreter is shutting down")))
}

/// The error of the library for an exception of ``socket`` and ``ssl``. Any other one, such as that of a signal
/// handler or one that another thread has sent, ends the whole call.
fn failure(py: Python<'_>, e: PyErr) -> io::Error {
    let e = match known(py, &e) {
        Ok(Some(error)) => return error,
        Ok(None) => e,
        // The handler of a signal can run while the exception is looked at, too.
        Err(other) => other,
    };
    let value = e.value(py).clone().into_any();
    if cancel::raise_in_the_end(py, e) {
        io::ErrorKind::WouldBlock.into()
    } else {
        // (No signal is handled on this thread.)
        io::Error::other(str_of(&value).unwrap_or_default())
    }
}

/// The error for an exception of ``socket`` and ``ssl``, `None` for any other one.
fn known(py: Python<'_>, e: &PyErr) -> PyResult<Option<io::Error>> {
    let ssl = py.import("ssl")?;
    let is = |name: &str| PyResult::Ok(e.is_instance(py, &ssl.getattr(name)?));
    let error = |kind| Ok(Some(io::Error::new(kind, str_of(e.value(py))?)));
    if is("SSLWantReadError")? || is("SSLWantWriteError")? {
        return Ok(Some(io::ErrorKind::WouldBlock.into()));
    }
    if is("SSLError")? {
        return error(if is("SSLEOFError")? || is("SSLZeroReturnError")? {
            io::ErrorKind::UnexpectedEof
        } else {
            io::ErrorKind::Other
        });
    }
    if let Some(number) = number(py, e) {
        return Ok(Some(io::Error::from_raw_os_error(number)));
    }
    // The main thread never lets a socket wait. So a `TimeoutError` there comes from the handler of a signal.
    if e.is_instance_of::<PyTimeoutError>(py) && !cancel::handles_signals(py)? {
        return error(io::ErrorKind::TimedOut);
    }
    Ok(None)
}

/// The number that the operating system has given an ``OSError``.
fn number(py: Python<'_>, e: &PyErr) -> Option<i32> {
    if !e.is_instance_of::<PyOSError>(py) {
        return None;
    }
    let of = |name| e.value(py).getattr(name).ok()?.extract().ok();
    ["winerror", "errno"].into_iter().find_map(of)
}
