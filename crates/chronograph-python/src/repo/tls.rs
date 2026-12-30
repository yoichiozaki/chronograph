//! Connections with TLS, which the modules ``socket`` and ``ssl`` of Python make.

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use chronograph_core as core;
use core::{Connection, Connector, TcpConnector};
use pyo3::exceptions::{PyOSError, PyTimeoutError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::cancel;
use crate::ending;
use crate::type_name;

/// The most bytes that one call of Python moves.
const PIECE: usize = 64 << 10;
/// The longest that one call of Python waits for the other side: the end of the process waits for that call.
const SLICE: Duration = Duration::from_millis(100);

/// Opens connections with an ``ssl.SSLContext``.
pub(super) struct Tls {
    context: Py<PyAny>,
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
            tcp: TcpConnector::new(),
        })
    }
}

impl Connector for Tls {
    fn connect(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>> {
        let socket = (self.tcp).open_with((host, port), |address| {
            attached(|py| Ok(open(py, address, timeout)?.unbind()))
        })?;
        let secure = attached(|py| {
            let socket = socket.bind(py);
            // Certificates have no dot behind the name, which only tells resolvers that it is complete.
            let name = host.strip_suffix('.').unwrap_or(host);
            let options = PyDict::new(py);
            options.set_item("server_hostname", name)?;
            // An answer that is cut off must not look complete.
            options.set_item("suppress_ragged_eofs", false)?;
            options.set_item("do_handshake_on_connect", false)?;
            let wrapped =
                self.context
                    .bind(py)
                    .call_method("wrap_socket", (socket,), Some(&options));
            match wrapped {
                Ok(secure) => Ok(secure.unbind()),
                Err(e) => {
                    socket.call_method0("close")?;
                    Err(e)
                }
            }
        })?;
        let mut secure = Secure {
            socket: Some(secure),
            wait: timeout,
            slice: None,
        };
        let shaken = secure.patiently(|socket| socket.call_method0("do_handshake").map(drop));
        shaken.map_err(|e| match e.kind() {
            // The other side is gone already.
            io::ErrorKind::NotConnected => {
                let why = "the connection was closed before the TLS handshake";
                io::Error::new(io::ErrorKind::ConnectionReset, why)
            }
            _ => e,
        })?;
        Ok(Box::new(secure))
    }
}

/// A ``socket.socket`` that is connected to `address`. It waits as long as `timeout` for anything else, too.
fn open(py: Python<'_>, address: SocketAddr, timeout: Duration) -> PyResult<Bound<'_, PyAny>> {
    let module = py.import("socket")?;
    let host = match address {
        SocketAddr::V6(a) if a.scope_id() != 0 => format!("{}%{}", a.ip(), a.scope_id()),
        _ => address.ip().to_string(),
    };
    let target = ((host, address.port()), limit(timeout));
    let socket = module.call_method1("create_connection", target)?;
    // As for connections without TLS: without it, requests only take longer.
    let option = (
        module.getattr("IPPROTO_TCP")?,
        module.getattr("TCP_NODELAY")?,
        1,
    );
    let _ = socket.call_method1("setsockopt", option);
    Ok(socket)
}

/// A connected ``ssl.SSLSocket``.
struct Secure {
    /// Taken when it is closed.
    socket: Option<Py<PyAny>>,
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
    core::cancel::shield(|| ending::visit(run))
        .unwrap_or_else(|| Err(io::Error::other("the interpreter is shutting down")))
}

/// The error of the library for an exception of ``socket`` and ``ssl``. Any other one, such as that of a signal
/// handler or one that another thread has sent, ends the whole call.
fn failure(py: Python<'_>, e: PyErr) -> io::Error {
    let text = e.value(py).to_string();
    let ssl = py.import("ssl").ok();
    let is = |name: &str| {
        let class = ssl.as_ref().and_then(|ssl| ssl.getattr(name).ok());
        class.is_some_and(|class| e.is_instance(py, &class))
    };
    if is("SSLError") {
        let kind = if is("SSLWantReadError") || is("SSLWantWriteError") {
            io::ErrorKind::WouldBlock
        } else if is("SSLEOFError") || is("SSLZeroReturnError") {
            io::ErrorKind::UnexpectedEof
        } else {
            io::ErrorKind::Other
        };
        return io::Error::new(kind, text);
    }
    if let Some(number) = number(py, &e) {
        return io::Error::from_raw_os_error(number);
    }
    // The main thread never lets a socket wait. So a `TimeoutError` there comes from the handler of a signal.
    if e.is_instance_of::<PyTimeoutError>(py) && !cancel::handles_signals(py).unwrap_or(false) {
        return io::Error::new(io::ErrorKind::TimedOut, text);
    }
    if cancel::raise_in_the_end(py, e) {
        io::ErrorKind::WouldBlock.into()
    } else {
        io::Error::other(text)
    }
}

/// The number that the operating system has given an ``OSError``.
fn number(py: Python<'_>, e: &PyErr) -> Option<i32> {
    if !e.is_instance_of::<PyOSError>(py) {
        return None;
    }
    let of = |name| e.value(py).getattr(name).ok()?.extract().ok();
    ["winerror", "errno"].into_iter().find_map(of)
}
