//! How a client reaches its server.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Opens the connections of a [`RemoteRepository`](super::RemoteRepository), for example with TLS (see
/// [`with_connector`](super::RemoteRepository::with_connector)). One connection carries request after
/// request, as long as the server keeps it open and no more than 10 seconds pass between them.
pub trait Connector: Send + Sync {
    /// A connection to `host` and `port` that is ready for the request: with TLS, after the handshake
    /// and with the certificate and its name checked. The client sends nothing before it is there, and
    /// closes it by dropping it.
    ///
    /// It gives up after `timeout`. On a thread that a token may stop ([`crate::cancel`]), the client
    /// calls it in a thread of its own, which it leaves to itself if it has to stop.
    ///
    /// Errors of the kinds `ConnectionReset`, `ConnectionAborted`, `BrokenPipe` and `UnexpectedEof`
    /// are worth another attempt; all others end the request. A certificate that is refused must be
    /// one of the others.
    fn connect(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>>;

    /// Told of the error of an attempt on the thread that waits for the connection, which is not always
    /// the one that made it. What it returns counts: by default, the same error.
    fn failed(&self, error: io::Error) -> io::Error {
        error
    }
}

/// A connection that a [`Connector`] has opened.
///
/// A read of no bytes means that the other side has ended the data (with TLS: by `close_notify`). A
/// TLS connection that just breaks off is an error of the kind `UnexpectedEof`.
pub trait Connection: Read + Write + Send {
    /// How long each of the next reads, writes and flushes waits at most. With zero, they do not wait
    /// at all. One that ends for this reason fails with the kind `WouldBlock` or `TimedOut`; with
    /// zero, it has lost nothing and is made again, with the same bytes.
    fn set_wait(&mut self, wait: Duration) -> io::Result<()>;
}

impl Connection for &TcpStream {
    fn set_wait(&mut self, wait: Duration) -> io::Result<()> {
        self.set_nonblocking(wait.is_zero())?;
        if !wait.is_zero() {
            unless_reset(self.set_read_timeout(Some(wait)))?;
            unless_reset(self.set_write_timeout(Some(wait)))?;
        }
        Ok(())
    }
}

impl Connection for TcpStream {
    fn set_wait(&mut self, wait: Duration) -> io::Result<()> {
        (&*self).set_wait(wait)
    }
}

impl<C: Connection + ?Sized> Connection for Box<C> {
    fn set_wait(&mut self, wait: Duration) -> io::Result<()> {
        (**self).set_wait(wait)
    }
}

/// macOS refuses options (`EINVAL`) for a connection that the other side has reset. The read or write
/// that they are for would have said so. (`set_nonblocking` sets no such option and works in every
/// state.)
pub(super) fn unless_reset(option: io::Result<()>) -> io::Result<()> {
    option.map_err(|e| match e.kind() {
        io::ErrorKind::InvalidInput => io::ErrorKind::ConnectionReset.into(),
        _ => e,
    })
}

/// Opens TCP connections without TLS, to which a [`Connector`] with a TLS library adds its own part (see
/// the example of [`RemoteRepository`](super::RemoteRepository)).
///
/// Not every address of a host has to answer: `localhost` is often an IPv6 address first, and Windows takes
/// two seconds to find out that nobody listens there. So keep the connector for all connections to a host. It
/// begins with the address that has answered last, as long as the host still has it.
#[derive(Debug, Default)]
pub struct TcpConnector {
    /// The address of the host that answered last.
    preferred: Mutex<Option<SocketAddr>>,
}

impl TcpConnector {
    /// A connector that knows no address yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// A connection to the first address of `host` that answers. Each of them has the whole `timeout`.
    pub fn open(&self, host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
        self.open_with((host, port), |address| {
            let stream = TcpStream::connect_timeout(&address, timeout)?;
            // (Without it, requests only take longer.)
            let _ = stream.set_nodelay(true);
            Ok(stream)
        })
    }

    /// [`open`](Self::open) for the sockets of another library, which `connect` opens: it gets one address
    /// after the other until it succeeds.
    pub fn open_with<S>(
        &self,
        host: impl ToSocketAddrs,
        mut connect: impl FnMut(SocketAddr) -> io::Result<S>,
    ) -> io::Result<S> {
        let mut last = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
        let mut addresses: Vec<_> = host.to_socket_addrs()?.collect();
        let previous = *self.preferred();
        addresses.sort_by_key(|&address| Some(address) != previous);
        for address in addresses {
            match connect(address) {
                Ok(socket) => {
                    *self.preferred() = Some(address);
                    return Ok(socket);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn preferred(&self) -> MutexGuard<'_, Option<SocketAddr>> {
        self.preferred
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Connector for TcpConnector {
    fn connect(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>> {
        Ok(Box::new(self.open(host, port, timeout)?))
    }
}
