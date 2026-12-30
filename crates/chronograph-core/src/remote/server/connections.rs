//! The connections of a server and their end.

use std::collections::HashMap;
use std::fmt;
use std::io::BufReader;
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::super::framing::{check_token, io_err};
use super::super::paced::{PAUSE, Paced};
use super::http::{Reply, respond};
use super::options::{Check, Kept, ServerOptions, credential};
use super::protocol::{Handled, handle};
use crate::cancel;
use crate::error::{Error, Result};
use crate::repo::Repository;

#[cfg(doc)]
use crate::RemoteRepository;

/// Connections served at the same time; further ones get `503`, unless one of these is idle or has
/// been silent since it came (see [`SILENCE_TIME`]).
const MAX_CONNECTIONS: usize = 64;
/// How long the server waits for a client that stalls while it sends a body or takes a reply (see
/// [`Paced`]).
pub(super) const SERVER_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(60)
};
/// How long a connection waits for its next request.
const IDLE_TIME: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(15)
};
/// How long a new connection keeps its place without a byte if the server is full.
const SILENCE_TIME: Duration = Duration::from_secs(1);
/// Time a client has to send the request line and headers.
const HEAD_DEADLINE: Duration = Duration::from_secs(30);
/// After a reply sent before the request was read completely, the server reads (and discards)
/// what the client still sends for at most this long and this many bytes before closing, so
/// that the client receives the reply rather than a connection reset.
const LINGER_TIME: Duration = Duration::from_secs(2);
const LINGER_BYTES: usize = 1 << 20;
/// The same for a client that found the server full: the accepting thread reads it, without any wait.
const BUSY_BYTES: usize = 1 << 17;

/// State shared by the accepting thread and the connection threads.
pub(in crate::remote) struct Shared {
    pub(in crate::remote) repo: Repository,
    /// The [`credential`]s of the two tokens.
    pub(super) token: Option<[u8; 32]>,
    pub(super) read_token: Option<[u8; 32]>,
    /// The names and [`credential`]s of [`ServerOptions::with_user`].
    pub(super) users: Vec<(String, [u8; 32])>,
    pub(super) check: Option<Check>,
    /// Shared by the checks that are loading their two snapshots, which have to belong together.
    pub(super) loading: RwLock<()>,
    pub(in crate::remote) kept: Mutex<Kept>,
    stop: AtomicBool,
    /// Set by [`RepositoryServer::drain`]: requests not yet executing are refused.
    draining: AtomicBool,
    connections: Mutex<Connections>,
    /// Notified whenever a connection ends or becomes idle.
    ended: Condvar,
}

/// The connections being served.
#[derive(Default)]
pub(in crate::remote) struct Connections {
    pub(in crate::remote) open: HashMap<u64, Open>,
    next: u64,
}

pub(in crate::remote) struct Open {
    /// A handle to cut the connection short.
    pub(in crate::remote) stream: Option<TcpStream>,
    pub(in crate::remote) state: State,
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::remote) enum State {
    /// The first byte of the first request is awaited, since then.
    Silent(Instant),
    /// A request arrives.
    Reading,
    /// A request is executed or answered.
    Executing,
    /// The next request is awaited, since then.
    Idle(Instant),
}

impl Open {
    /// Ends the connection for both sides. That wakes a blocked read on POSIX; Windows leaves it
    /// blocked until its deadline, but nothing blocks on an idle connection.
    fn cut(&self) {
        if let Some(stream) = &self.stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl Connections {
    /// Cuts the connection that has been idle for longest, or else the one that has been silent for longest
    /// since it came, unless that is new. Its place is free then.
    fn evict(&mut self) {
        let waiting = self.open.iter().filter_map(|(&id, open)| match open.state {
            State::Idle(since) => Some((false, since, id)),
            // (Without a handle, nothing could cut it short.)
            State::Silent(since) if since.elapsed() > SILENCE_TIME && open.stream.is_some() => {
                Some((true, since, id))
            }
            _ => None,
        });
        if let Some(open) = waiting.min().and_then(|(_, _, id)| self.open.remove(&id)) {
            open.cut();
        }
    }
}

pub(in crate::remote) struct Connection {
    shared: Arc<Shared>,
    pub(in crate::remote) id: u64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.connections().open.remove(&self.id);
        self.shared.ended.notify_all();
    }
}

impl Shared {
    pub(in crate::remote) fn connections(&self) -> MutexGuard<'_, Connections> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a new connection, in the place of one that waits if need be; `None` if the server is full.
    pub(in crate::remote) fn open(self: &Arc<Self>, stream: &TcpStream) -> Option<Connection> {
        let mut c = self.connections();
        if c.open.len() >= MAX_CONNECTIONS {
            c.evict();
        }
        if c.open.len() >= MAX_CONNECTIONS {
            return None;
        }
        let id = c.next;
        c.next += 1;
        let open = Open {
            stream: stream.try_clone().ok(),
            state: State::Silent(Instant::now()),
        };
        c.open.insert(id, open);
        Some(Connection {
            shared: Arc::clone(self),
            id,
        })
    }

    /// Marks the new connection `id` as reading its first request, unless it has been cut meanwhile.
    fn hear(&self, id: u64) -> bool {
        let mut c = self.connections();
        let entry = c.open.get_mut(&id);
        entry.map(|entry| entry.state = State::Reading).is_some()
    }

    /// Marks connection `id` as executing its request, unless the server is draining.
    pub(in crate::remote) fn begin(&self, id: u64) -> bool {
        let mut c = self.connections();
        if self.draining.load(Ordering::SeqCst) {
            return false;
        }
        if let Some(entry) = c.open.get_mut(&id) {
            entry.state = State::Executing;
        }
        true
    }

    /// Whether no further request is taken.
    fn ends(&self) -> bool {
        self.stop.load(Ordering::SeqCst) || self.draining.load(Ordering::SeqCst)
    }

    /// Marks connection `id` as waiting for its next request, unless it has to end.
    fn rest(&self, id: u64) -> bool {
        let mut c = self.connections();
        let ends = self.ends();
        match c.open.get_mut(&id) {
            // (Without a handle, nothing could cut it short.)
            Some(entry) if !ends && entry.stream.is_some() => {
                entry.state = State::Idle(Instant::now());
                self.ended.notify_all();
                true
            }
            _ => false,
        }
    }

    /// Marks connection `id` as reading its next request, unless it has been cut meanwhile.
    fn resume(&self, id: u64) -> bool {
        let mut c = self.connections();
        let ends = self.ends();
        match c.open.get_mut(&id) {
            Some(entry) if !ends => {
                entry.state = State::Reading;
                true
            }
            _ => false,
        }
    }
}

/// Serves a [`Repository`] over HTTP to [`RemoteRepository`] clients (see the module
/// documentation for the protocol and its limits). Each connection has its own thread; the
/// repository's own locking keeps concurrent pushes from clients and local processes safe.
/// Stops when dropped.
pub struct RepositoryServer {
    pub(in crate::remote) shared: Arc<Shared>,
    addr: SocketAddr,
    acceptor: Option<JoinHandle<()>>,
}

impl fmt::Debug for RepositoryServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let users = self.shared.users.iter().map(|(name, _)| name);
        f.debug_struct("RepositoryServer")
            .field("address", &self.addr)
            .field("repository", &self.shared.repo.path())
            .field("token", &self.shared.token.map(|_| "<hidden>"))
            .field("read_token", &self.shared.read_token.map(|_| "<hidden>"))
            .field("users", &users.collect::<Vec<_>>())
            .finish()
    }
}

/// An address the server can be reached at locally (the loopback for a wildcard bind).
fn reachable(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => (Ipv4Addr::LOCALHOST, addr.port()).into(),
        IpAddr::V6(ip) if ip.is_unspecified() => (Ipv6Addr::LOCALHOST, addr.port()).into(),
        _ => addr,
    }
}

impl RepositoryServer {
    /// Serves `repo` on `addr` (port 0 picks a free port) on a background thread. With a
    /// `token`, every request must carry it. `InvalidArgument` for a token with spaces or
    /// non-ASCII characters, `Io` when the address cannot be bound.
    pub fn start(
        repo: Repository,
        addr: impl ToSocketAddrs,
        token: Option<String>,
    ) -> Result<RepositoryServer> {
        let options = ServerOptions {
            token,
            ..ServerOptions::default()
        };
        RepositoryServer::start_with(repo, addr, options)
    }

    /// [`RepositoryServer::start`] with the tokens of `options`, one of which may allow reading
    /// only, and with their check of what is pushed. `InvalidArgument` also if two tokens are the same, or
    /// a user has an empty name.
    pub fn start_with(
        repo: Repository,
        addr: impl ToSocketAddrs,
        options: ServerOptions,
    ) -> Result<RepositoryServer> {
        let ServerOptions {
            token,
            read_token,
            users,
            check,
        } = options;
        for t in [&token, &read_token]
            .into_iter()
            .flatten()
            .chain(users.values())
        {
            check_token(t)?;
        }
        if token.is_some() && token == read_token {
            return Err(Error::InvalidArgument(
                "the token that allows reading only must differ from the one that allows writing"
                    .into(),
            ));
        }
        let mut others: Vec<_> = [&token, &read_token].into_iter().flatten().collect();
        for (name, t) in &users {
            if name.is_empty() {
                return Err(Error::InvalidArgument(
                    "the name of a user must not be empty".into(),
                ));
            }
            if others.contains(&t) {
                return Err(Error::InvalidArgument(format!(
                    "all tokens must be different, but the one of {name:?} is there twice"
                )));
            }
            others.push(t);
        }
        let listener = TcpListener::bind(addr).map_err(|e| io_err("server address", e))?;
        let addr = listener
            .local_addr()
            .map_err(|e| io_err("server address", e))?;
        let shared = Arc::new(Shared {
            repo,
            token: token.as_deref().map(credential),
            read_token: read_token.as_deref().map(credential),
            users: users
                .into_iter()
                .map(|(name, t)| (name, credential(&t)))
                .collect(),
            check,
            loading: RwLock::default(),
            kept: Mutex::default(),
            stop: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            connections: Mutex::new(Connections::default()),
            ended: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let acceptor = thread::Builder::new()
            .name("chronograph-server".into())
            .spawn(move || accept(listener, worker))
            .map_err(|e| io_err("server thread", e))?;
        Ok(RepositoryServer {
            shared,
            addr,
            acceptor: Some(acceptor),
        })
    }

    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://` URL of the server (the loopback address if it listens on every interface).
    pub fn url(&self) -> String {
        format!("http://{}", reachable(self.addr))
    }

    /// Stops accepting connections and closes the idle ones; requests in progress complete on their own
    /// threads, and their connections end with the answer. Returns
    /// once the accepting thread has ended and the port is released (unless the server cannot
    /// reach its own address, in which case the thread ends at its next connection). See
    /// [`RepositoryServer::drain`] to wait for the requests in progress.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Stops gracefully, for example before a serving process exits: stops accepting
    /// connections like [`RepositoryServer::stop`], refuses the requests that are not being
    /// executed yet (nothing was done for them, and clients retry), and waits up to `timeout` for the
    /// requests being executed to complete, their replies, ref updates and the release of their
    /// lock files included. Returns whether they all completed in time. If the wait is cancelled
    /// ([`crate::cancel`]), the server is stopped all the same.
    pub fn drain(mut self, timeout: Duration) -> bool {
        self.shutdown();
        let deadline = Instant::now().checked_add(timeout);
        let mut c = self.shared.connections();
        self.shared.draining.store(true, Ordering::SeqCst);
        let executes = |open: &Open| open.state == State::Executing;
        // (None of them can execute anything any more.)
        c.open.values().filter(|o| !executes(o)).for_each(Open::cut);
        while c.open.values().any(executes) {
            let left = deadline.map_or(PAUSE, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            if left.is_zero() {
                return false;
            }
            // (The lock is released meanwhile, and for the look at the tokens.)
            drop(self.shared.ended.wait_timeout(c, left.min(PAUSE)));
            cancel::check();
            c = self.shared.connections();
        }
        true
    }

    /// Serves until the process ends, for programs whose only job is to serve (nothing can stop
    /// a server that `wait` consumed).
    pub fn wait(mut self) {
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for open in self.shared.connections().open.values() {
            if matches!(open.state, State::Idle(_)) {
                open.cut();
            }
        }
        if let Some(acceptor) = self.acceptor.take() {
            // Wake the blocking accept so that it sees the flag. If the server cannot be
            // reached (a firewall, say), the thread ends at its next connection instead of
            // blocking this call.
            let woke = TcpStream::connect_timeout(&reachable(self.addr), Duration::from_secs(2));
            if woke.is_ok() {
                let _ = acceptor.join();
            }
        }
    }
}

impl Drop for RepositoryServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept(listener: TcpListener, shared: Arc<Shared>) {
    for conn in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let stream = match conn {
            Ok(stream) => stream,
            Err(_) => {
                // Out of descriptors, for example: do not spin.
                thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let Some(worker) = shared.open(&stream) else {
            refuse_busy(&stream);
            continue;
        };
        let _ = thread::Builder::new()
            .name("chronograph-connection".into())
            .spawn(move || serve_connection(&stream, &worker.shared, worker.id));
    }
}

/// Answers `503 Busy` on the accepting thread without blocking it: discards only what the
/// client has already sent (so that closing does not reset the connection before it reads the
/// reply), then closes.
fn refuse_busy(stream: &TcpStream) {
    let _ = respond(
        stream,
        "GET",
        Reply::text(503, "Busy\ntoo many connections"),
        false,
        Duration::from_secs(1),
    );
    let _ = stream.shutdown(Shutdown::Write);
    let mut connection = Paced::new(stream, Duration::ZERO);
    discard(&mut connection, BUSY_BYTES, Duration::ZERO);
}

fn serve_connection(stream: &TcpStream, shared: &Shared, id: u64) {
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(Paced::new(stream, HEAD_DEADLINE));
    reader.get_mut().grant(HEAD_DEADLINE, false);
    // (If nothing comes, `handle` finds that out again and answers.)
    arrives(reader.get_mut());
    if !shared.hear(id) {
        return;
    }
    let read_all = loop {
        let Handled {
            method,
            reply,
            read_all,
            keeps,
        } = handle(stream, &mut reader, shared, id);
        let keeps = keeps && !shared.ends();
        let sent = respond(stream, &method, reply, keeps, SERVER_TIMEOUT);
        if !keeps || sent.is_err() || !shared.rest(id) {
            break read_all;
        }
        if !next_request(&mut reader) || !shared.resume(id) {
            break true;
        }
        reader.get_mut().grant(HEAD_DEADLINE, false);
    };
    // To close the socket is not enough: on Windows a child process inherits what `accept` returns, whoever starts
    // one meanwhile, and the connection would stay open for as long as that runs.
    let _ = stream.shutdown(Shutdown::Write);
    if !read_all {
        discard(reader.get_mut(), LINGER_BYTES, LINGER_TIME);
    }
}

/// Waits for the next request on an idle connection.
fn next_request(reader: &mut BufReader<Paced<&TcpStream>>) -> bool {
    if !reader.buffer().is_empty() {
        return true;
    }
    let connection = reader.get_mut();
    connection.grant(IDLE_TIME, false);
    arrives(connection)
}

/// Waits for the next byte, for as long as was granted. Whether it has come.
fn arrives(connection: &mut Paced<&TcpStream>) -> bool {
    let peek = |stream: &mut &TcpStream| stream.peek(&mut [0]);
    // On Windows, nothing wakes a blocked read when the connection is cut, so it is asked again and again.
    let arrived = match cfg!(windows) {
        true => connection.when_ready(peek),
        false => connection.blocking(peek),
    };
    arrived.is_ok_and(|bytes| bytes > 0)
}

/// Discards what the client still sends, at most this many bytes and for this long.
fn discard(connection: &mut Paced<&TcpStream>, bytes: usize, time: Duration) {
    let begin = Instant::now();
    let mut sink = [0u8; 8192];
    let mut left = bytes;
    while left > 0 {
        let wait = time.saturating_sub(begin.elapsed());
        match connection.read_within(&mut sink, wait) {
            Ok(Some(n)) if n > 0 => left = left.saturating_sub(n),
            _ => break,
        }
    }
}
