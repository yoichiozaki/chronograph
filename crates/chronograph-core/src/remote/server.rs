//! The server: a repository for clients on other machines.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::framing::{
    FORMAT_HEADER, MAX_BODY, MAX_LINE, check_token, frames, io_err, parse_id, parse_id_lines,
    parse_length, put_frame, read_body, read_headers, read_line, wire,
};
use super::paced::{PAUSE, Paced};
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::repo::{
    CommitId, MAX_BATCH, MERGE_FORMAT, Remote, Repository, check_ref_name, name_below, refusal,
    sha256,
};

#[cfg(doc)]
use super::RemoteRepository;

/// Largest body of the requests other than object uploads.
const MAX_SMALL_BODY: u64 = 1024;
/// Connections served at the same time; further ones get `503`.
const MAX_CONNECTIONS: usize = 64;
/// How long the server waits for a client that stalls while it sends a body or takes a reply (see
/// [`Paced`]).
const SERVER_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(60)
};
/// Time a client has to send the request line and headers.
const HEAD_DEADLINE: Duration = Duration::from_secs(30);
/// After a reply sent before the request was read completely, the server reads (and discards)
/// what the client still sends for at most this long and this many bytes before closing, so
/// that the client receives the reply rather than a connection reset.
const LINGER_TIME: Duration = Duration::from_secs(2);
const LINGER_BYTES: usize = 1 << 20;
/// How much of the reason of a [`Check`] clients get, in bytes. They read 64 KiB of an error.
const MAX_REASON: usize = 32 * 1024;

/// So many checks leave in memory what they have loaded, or one for each thousand versions there if that is
/// more: to clear it takes time for each version.
pub(super) const CHECKS_KEPT: usize = 16;
/// How many nodes and edges the versions have in all that a server keeps for the next checks.
pub(super) const MAX_KEPT: usize = if cfg!(test) { 8 } else { 10_000_000 };

/// The digest by which the server recognizes the `Authorization` header that carries `token`.
/// Digests are compared instead of tokens, so that the time tells neither where a guess is wrong
/// nor how long the token is.
pub(super) fn credential(token: &str) -> [u8; 32] {
    sha256(format!("Bearer {token}").as_bytes())
}

/// Compares in time independent of where the inputs differ.
pub(super) fn same_secret(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

type CheckFn =
    dyn Fn(&str, Option<&Snapshot>, &Snapshot) -> std::result::Result<(), String> + Send + Sync;

/// The function of [`ServerOptions::with_check`]. Only the same one is equal.
#[derive(Clone)]
struct Check(Arc<CheckFn>);

impl PartialEq for Check {
    fn eq(&self, other: &Check) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Check {}

/// Who may use a [`RepositoryServer`] (see [`RepositoryServer::start_with`]), and what may be pushed to it
/// ([`ServerOptions::with_check`]).
///
/// | `token` | `read_token` | read | write |
/// |---|---|---|---|
/// | no | no | everybody | everybody |
/// | yes | no | with `token` | with `token` |
/// | yes | yes | with either | with `token` |
/// | no | yes | with `read_token` | nobody |
///
/// ```
/// use chronograph_core::ServerOptions;
///
/// let options = ServerOptions::new().with_token("s3cret").with_read_token("public");
/// assert!(!format!("{options:?}").contains("s3cret"));
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerOptions {
    /// The token that allows reading and writing.
    pub token: Option<String>,
    /// A token that allows reading only.
    pub read_token: Option<String>,
    check: Option<Check>,
}

impl fmt::Debug for ServerOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerOptions")
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("read_token", &self.read_token.as_ref().map(|_| "<hidden>"))
            .field("check", &self.check.as_ref().map(|_| "<function>"))
            .finish()
    }
}

impl ServerOptions {
    /// No tokens: whoever can connect can read and write.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with the token that allows reading and writing.
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Returns these options with a token that allows reading only.
    pub fn with_read_token(mut self, token: impl Into<String>) -> Self {
        self.read_token = Some(token.into());
        self
    }

    /// Returns these options with a function that is asked before a client moves a ref: with the name of
    /// the ref, the snapshot that it holds (`None`: there is no such ref) and the one that it would get. An
    /// `Err` leaves the ref where it is, and the client gets the text (up to 32 KiB of it) with
    /// [`Error::PushRejected`].
    ///
    /// The commits are stored by then, and stay until [`Repository::gc`] removes them. A push can bring
    /// several commits, of which `check` gets the last: the others are in its history. No lock is held
    /// meanwhile, so a check that takes long delays only its own push, and `check` runs on several threads at
    /// once. The ref moves only if it still holds what `check` has seen, otherwise `check` is asked again.
    /// If `check` panics, the ref stays, and the client learns only that the check failed.
    ///
    /// A client waits for the answer as long as its timeout ([`RemoteRepository::with_timeout`]), the
    /// time of the check included. If it gives up earlier, the server still finishes the check and moves the
    /// ref if it is accepted; another push tells what came of it.
    ///
    /// Only what comes through the server is checked, not what a [`Repository`] of the same directory does.
    ///
    /// The server loads the snapshots into its memory. It keeps those that the refs hold after a check, because the
    /// next push builds on them: then `held` is the version that `check` has accepted before, also for an index
    /// that `check` has made of it. Beyond ten million nodes and edges in all, it lets go of the refs that were checked
    /// longest ago, and loads them again when they are pushed to, as versions of another lineage. Nothing of what
    /// `check` has refused stays.
    ///
    /// ```
    /// use chronograph_core::{
    ///     Error, Graph, RemoteRepository, Repository, RepositoryServer, ServerOptions,
    /// };
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-check-doc-{}", std::process::id()));
    /// let options = ServerOptions::new().with_check(|name, _held, next| {
    ///     if name != "main" || next.node_count() <= 1 {
    ///         return Ok(());
    ///     }
    ///     Err("main takes only small graphs".into())
    /// });
    /// let origin = Repository::init(dir.join("origin"))?;
    /// let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options)?;
    ///
    /// let local = Repository::init(dir.join("local"))?;
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// local.publish("main", &g.commit("v1"), None)?;
    /// let pushed = local.push(&RemoteRepository::new(&server.url())?, "main");
    /// assert!(matches!(pushed, Err(Error::PushRejected { reason, .. }) if reason.contains("small")));
    /// # server.stop();
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn with_check(
        mut self,
        check: impl Fn(&str, Option<&Snapshot>, &Snapshot) -> std::result::Result<(), String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.check = Some(Check(Arc::new(check)));
        self
    }
}

/// What a request may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Nothing,
    Read,
    Write,
}

/// State shared by the accepting thread and the connection threads.
pub(super) struct Shared {
    pub(super) repo: Repository,
    /// The [`credential`]s of the two tokens.
    token: Option<[u8; 32]>,
    read_token: Option<[u8; 32]>,
    check: Option<Check>,
    /// Shared by the checks that are loading their two snapshots, which have to belong together.
    loading: RwLock<()>,
    kept: Mutex<Kept>,
    stop: AtomicBool,
    /// Set by [`RepositoryServer::drain`]: requests not yet executing are refused.
    draining: AtomicBool,
    connections: Mutex<Connections>,
    /// Notified whenever a connection ends.
    ended: Condvar,
}

/// What checks have left in the memory of a server.
#[derive(Default)]
struct Kept {
    /// What each ref held after its last check, the latest one at the end.
    tips: Vec<(String, Snapshot)>,
    /// How many checks there were since everything else was forgotten.
    checks: usize,
}

/// The connections being served: a handle to cut each one short and whether it is executing
/// its request.
#[derive(Default)]
pub(super) struct Connections {
    pub(super) open: HashMap<u64, (Option<TcpStream>, bool)>,
    next: u64,
}

pub(super) struct Connection {
    shared: Arc<Shared>,
    pub(super) id: u64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.connections().open.remove(&self.id);
        self.shared.ended.notify_all();
    }
}

impl Shared {
    pub(super) fn connections(&self) -> MutexGuard<'_, Connections> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// What the `Authorization` header of a request allows. Both tokens are always compared.
    fn access(&self, authorization: Option<&str>) -> Access {
        if self.token.is_none() && self.read_token.is_none() {
            return Access::Write;
        }
        let given = sha256(authorization.unwrap_or("").as_bytes());
        let write = self.token.is_some_and(|t| same_secret(&given, &t));
        let read = self.read_token.is_some_and(|t| same_secret(&given, &t));
        match (write, read) {
            (true, _) => Access::Write,
            (false, true) => Access::Read,
            (false, false) => Access::Nothing,
        }
    }

    /// Registers a new connection; `None` if the server is full.
    pub(super) fn open(self: &Arc<Self>, stream: &TcpStream) -> Option<Connection> {
        let mut c = self.connections();
        if c.open.len() >= MAX_CONNECTIONS {
            return None;
        }
        let id = c.next;
        c.next += 1;
        c.open.insert(id, (stream.try_clone().ok(), false));
        Some(Connection {
            shared: Arc::clone(self),
            id,
        })
    }

    /// Marks connection `id` as executing its request, unless the server is draining.
    pub(super) fn begin(&self, id: u64) -> bool {
        let mut c = self.connections();
        if self.draining.load(Ordering::SeqCst) {
            return false;
        }
        if let Some(entry) = c.open.get_mut(&id) {
            entry.1 = true;
        }
        true
    }

    /// The snapshots for a check: of the commit that the ref holds and of the one that is pushed, which is not
    /// remembered.
    fn load(&self, held: Option<CommitId>, next: CommitId) -> Result<(Option<Snapshot>, Snapshot)> {
        let _shared = self.loading.read().unwrap_or_else(PoisonError::into_inner);
        let held = held.map(|held| self.repo.load(held)).transpose()?;
        Ok((held, self.repo.load_aside(next)?))
    }

    /// Remembers `tip`, which ref `name` holds after a check. From time to time, everything else is forgotten: how the
    /// versions before the tips were stored in memory, and the refs that are too much (see [`MAX_KEPT`]).
    fn settle(&self, name: &str, tip: Snapshot) {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        self.repo.remember(&tip);
        kept.tips.retain(|(other, _)| other != name);
        kept.tips.push((name.into(), tip));
        kept.checks += 1;
        if kept.checks < CHECKS_KEPT.max(self.repo.remembered() / 1000) {
            return;
        }
        let _alone = match self.loading.try_write() {
            Ok(alone) => alone,
            Err(TryLockError::Poisoned(alone)) => alone.into_inner(),
            Err(TryLockError::WouldBlock) => return, // The next check does it.
        };
        let mut size = 0;
        let fitting = kept.tips.iter().rev().take_while(|(_, tip)| {
            size += tip.node_count() + tip.edge_count();
            size <= MAX_KEPT
        });
        let others = kept.tips.len() - fitting.count().max(1);
        kept.tips.drain(..others);
        self.repo.forget();
        for (_, tip) in &kept.tips {
            self.repo.remember(tip);
        }
        kept.checks = 0;
    }
}

/// Serves a [`Repository`] over HTTP to [`RemoteRepository`] clients (see the module
/// documentation for the protocol and its limits). Each connection runs on its own thread; the
/// repository's own locking keeps concurrent pushes from clients and local processes safe.
/// Stops when dropped.
pub struct RepositoryServer {
    pub(super) shared: Arc<Shared>,
    addr: SocketAddr,
    acceptor: Option<JoinHandle<()>>,
}

impl fmt::Debug for RepositoryServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepositoryServer")
            .field("address", &self.addr)
            .field("repository", &self.shared.repo.path())
            .field("token", &self.shared.token.map(|_| "<hidden>"))
            .field("read_token", &self.shared.read_token.map(|_| "<hidden>"))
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
    /// only, and with their check of what is pushed. `InvalidArgument` if both are the same.
    pub fn start_with(
        repo: Repository,
        addr: impl ToSocketAddrs,
        options: ServerOptions,
    ) -> Result<RepositoryServer> {
        let ServerOptions {
            token,
            read_token,
            check,
        } = options;
        for t in [&token, &read_token].into_iter().flatten() {
            check_token(t)?;
        }
        if token.is_some() && token == read_token {
            return Err(Error::InvalidArgument(
                "the token that allows reading only must differ from the one that allows writing"
                    .into(),
            ));
        }
        let listener = TcpListener::bind(addr).map_err(|e| io_err("server address", e))?;
        let addr = listener
            .local_addr()
            .map_err(|e| io_err("server address", e))?;
        let shared = Arc::new(Shared {
            repo,
            token: token.as_deref().map(credential),
            read_token: read_token.as_deref().map(credential),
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

    /// Stops accepting connections; requests in progress complete on their own threads. Returns
    /// once the accepting thread has ended and the port is released (unless the server cannot
    /// reach its own address, in which case the thread ends at its next connection). See
    /// [`RepositoryServer::drain`] to wait for the requests in progress.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Stops gracefully, for example before a serving process exits: stops accepting
    /// connections like [`RepositoryServer::stop`], refuses the requests that are not being
    /// executed yet (nothing was done for them, and clients retry; idle connections are closed
    /// where the platform allows, and are not waited for), and waits up to `timeout` for the
    /// requests being executed to complete, their replies, ref updates and the release of their
    /// lock files included. Returns whether they all completed in time. If the wait is cancelled
    /// ([`crate::cancel`]), the server is stopped all the same.
    pub fn drain(mut self, timeout: Duration) -> bool {
        self.shutdown();
        let deadline = Instant::now().checked_add(timeout);
        let mut c = self.shared.connections();
        self.shared.draining.store(true, Ordering::SeqCst);
        for (stream, executing) in c.open.values() {
            if let (Some(stream), false) = (stream, executing) {
                // Wakes a blocked read on POSIX; Windows leaves it blocked until its deadline,
                // which is harmless, as such a connection can no longer execute anything.
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        while c.open.values().any(|&(_, executing)| executing) {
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
        Duration::from_secs(1),
    );
    let _ = stream.shutdown(Shutdown::Write);
    if stream.set_nonblocking(true).is_ok() {
        let mut sink = [0u8; 8192];
        let mut reader = stream;
        for _ in 0..16 {
            match reader.read(&mut sink) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
    }
}

/// The request line and headers of a request.
struct Head {
    method: String,
    path: String,
    authorization: Option<String>,
    length: u64,
    expect_continue: bool,
    /// Whether the client reads the objects of merges.
    knows_merges: bool,
}

/// The path that tells whether the server is ready, for load balancers and orchestrators.
const HEALTH: &str = "/healthz";

/// What a request asks for, decided from its head before its body is read.
enum Action {
    Health,
    ListRefs,
    GetRef(String),
    MoveRef(String),
    /// The ancestors of a commit, for clients that do not know merges.
    Chain(CommitId, usize),
    /// The history of a commit, or of those in the body.
    History(Option<CommitId>, usize),
    HasObjects,
    ReadObjects,
    WriteObjects,
    HasObject(CommitId),
    GetObject(CommitId),
    PutObject(CommitId),
}

impl Action {
    /// Whether the action changes the repository.
    fn writes(&self) -> bool {
        matches!(
            self,
            Action::MoveRef(_) | Action::WriteObjects | Action::PutObject(_)
        )
    }

    /// The largest body the action accepts.
    fn body_limit(&self) -> u64 {
        match self {
            Action::WriteObjects | Action::PutObject(_) => MAX_BODY,
            Action::HasObjects | Action::ReadObjects | Action::History(None, _) => {
                65 * MAX_BATCH as u64
            }
            _ => MAX_SMALL_BODY,
        }
    }
}

pub(super) struct Reply {
    pub(super) status: u16,
    content_type: &'static str,
    /// The methods of the path, for `405`.
    allow: Option<&'static str>,
    pub(super) body: Vec<u8>,
}

impl Reply {
    fn text(status: u16, text: impl Into<String>) -> Reply {
        Reply {
            status,
            content_type: "text/plain; charset=utf-8",
            allow: None,
            body: text.into().into_bytes(),
        }
    }

    fn bytes(status: u16, body: Vec<u8>) -> Reply {
        Reply {
            status,
            content_type: "application/octet-stream",
            allow: None,
            body,
        }
    }

    fn not_allowed(allow: &'static str) -> Reply {
        Reply {
            allow: Some(allow),
            ..Reply::text(405, format!("MethodNotAllowed\nuse {allow}"))
        }
    }

    fn bad_request(why: &str) -> Reply {
        Reply::text(400, format!("BadRequest\n{why}"))
    }

    /// A kind of failure and the fields that clients rebuild the error from.
    pub(super) fn failure((status, kind): wire::Kind, fields: impl fmt::Display) -> Reply {
        Reply::text(status, format!("{kind}\n{fields}"))
    }

    /// The reply for an error of the repository.
    pub(super) fn error(e: &Error) -> Reply {
        match e {
            Error::CommitNotFound(id) => Reply::failure(wire::COMMIT_NOT_FOUND, id),
            Error::RefNotFound(name) => Reply::failure(wire::REF_NOT_FOUND, name),
            Error::NotFastForward { name, current, new } => Reply::failure(
                wire::NOT_FAST_FORWARD,
                format_args!("{name}\n{current}\n{new}"),
            ),
            Error::PushRejected { name, reason } => {
                // The reason comes first, because clients that do not know the kind show the first line.
                let end = (0..=reason.len().min(MAX_REASON))
                    .rev()
                    .find(|&end| reason.is_char_boundary(end))
                    .unwrap_or(0);
                let more = if end < reason.len() { "…" } else { "" };
                let lines: Vec<_> = reason[..end].trim_end().lines().collect();
                Reply::failure(
                    wire::PUSH_REJECTED,
                    format_args!("{}{more}\n{name}", lines.join("\n")),
                )
            }
            Error::RefConflict {
                name,
                expected,
                actual,
            } => Reply::failure(
                wire::REF_CONFLICT,
                format_args!(
                    "{name}\n{}\n{}",
                    expected.as_deref().unwrap_or("-"),
                    actual.as_deref().unwrap_or("-")
                ),
            ),
            Error::InvalidFormat(m) => Reply::failure(wire::INVALID_FORMAT, m),
            Error::InvalidArgument(m) => Reply::failure(wire::INVALID_ARGUMENT, m),
            Error::Locked(_) => Reply::failure(wire::LOCKED, "the ref is locked by another writer"),
            // Server-side paths and I/O details stay on the server.
            _ => Reply::failure(wire::IO, "the server could not complete the request"),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

/// Sends `reply` to a client that takes it without stalling for longer than `wait`.
fn respond(stream: &TcpStream, method: &str, reply: Reply, wait: Duration) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\n",
        reply.status,
        reason(reply.status),
        reply.content_type
    );
    if reply.status == 401 {
        head.push_str("WWW-Authenticate: Bearer\r\n");
    }
    if let Some(allow) = reply.allow {
        head.push_str(&format!("Allow: {allow}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", reply.body.len()));
    let mut message = head.into_bytes();
    if method != "HEAD" {
        message.extend_from_slice(&reply.body);
    }
    Paced::new(stream, wait).write_all(&message)
}

fn serve_connection(stream: &TcpStream, shared: &Shared, id: u64) {
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(Paced::new(stream, HEAD_DEADLINE));
    reader.get_mut().grant(HEAD_DEADLINE, false);
    let (method, reply, read_all) = handle(stream, &mut reader, shared, id);
    let _ = respond(stream, &method, reply, SERVER_TIMEOUT);
    // To close the socket is not enough: on Windows a child process inherits what `accept` returns, whoever starts
    // one meanwhile, and the connection would stay open for as long as that runs.
    let _ = stream.shutdown(Shutdown::Write);
    if !read_all {
        reader.get_mut().grant(LINGER_TIME, false);
        linger(&mut reader);
    }
}

/// Answers one request on connection `id`. Returns the method, the reply, and whether the whole
/// request was read. The token, the path and the body size are checked before the body is read.
fn handle(
    stream: &TcpStream,
    reader: &mut BufReader<Paced<&TcpStream>>,
    shared: &Shared,
    id: u64,
) -> (String, Reply, bool) {
    let head = match read_head(reader) {
        Ok(head) => head,
        Err(reply) => return ("GET".into(), reply, false),
    };
    let method = head.method.clone();
    let rest_read = head.length == 0;
    let access = shared.access(head.authorization.as_deref());
    if access == Access::Nothing && head.path != HEALTH {
        let reply = Reply::text(401, "Unauthorized\nmissing or wrong token");
        return (method, reply, rest_read);
    }
    let action = match plan(&head) {
        Ok(action) => action,
        Err(reply) => return (method, reply, rest_read),
    };
    if action.writes() && access != Access::Write {
        let reply = Reply::failure(wire::FORBIDDEN, "the token allows reading only");
        return (method, reply, rest_read);
    }
    let limit = action.body_limit();
    if head.length > limit {
        let reply = Reply::text(413, format!("TooLarge\nthe body exceeds {limit} bytes"));
        return (method, reply, false);
    }
    if head.expect_continue && head.length > 0 {
        let go_ahead = b"HTTP/1.1 100 Continue\r\n\r\n";
        if Paced::new(stream, SERVER_TIMEOUT)
            .write_all(go_ahead)
            .is_err()
        {
            return (method, Reply::bad_request("connection failed"), false);
        }
    }
    reader.get_mut().grant(SERVER_TIMEOUT, true);
    let body = match read_body(reader, head.length) {
        Ok(body) => body,
        Err(_) => return (method, Reply::bad_request("incomplete body"), false),
    };
    if !shared.begin(id) {
        // Draining: nothing was done; clients retry `Busy`.
        return (
            method,
            Reply::text(503, "Busy\nthe server is shutting down"),
            true,
        );
    }
    let reply = execute(action, &body, shared).unwrap_or_else(|e| Reply::error(&e));
    (method, reply, true)
}

/// Discards what the client still sends (bounded by the reader's deadline and
/// [`LINGER_BYTES`]) after an early reply, then lets the connection close.
fn linger(reader: &mut impl Read) {
    let mut sink = [0u8; 8192];
    let mut left = LINGER_BYTES;
    while left > 0 {
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
}

fn read_head(reader: &mut impl BufRead) -> std::result::Result<Head, Reply> {
    let bad = Reply::bad_request;
    let line = read_line(reader, MAX_LINE).map_err(|_| bad("unreadable request line"))?;
    let mut parts = line.split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("malformed request line"));
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(bad("unsupported HTTP version"));
    }
    if !path.starts_with('/') {
        return Err(bad("the target must be an absolute path"));
    }
    let mut authorization = None;
    let mut expect_continue = false;
    let mut knows_merges = false;
    let length = read_headers(
        reader,
        true,
        |_| bad("unreadable header"),
        bad,
        |name, value| {
            if name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(Reply::text(
                    501,
                    "NotImplemented\nsend a Content-Length instead of a transfer encoding",
                ));
            } else if name.eq_ignore_ascii_case("authorization") {
                authorization = Some(value.trim().to_string());
            } else if name.eq_ignore_ascii_case("expect") {
                expect_continue |= value.trim().eq_ignore_ascii_case("100-continue");
            } else if name.eq_ignore_ascii_case(FORMAT_HEADER) {
                knows_merges = parse_length(value).is_some_and(|f| f >= u64::from(MERGE_FORMAT));
            }
            Ok(())
        },
    )?;
    Ok(Head {
        method: method.to_string(),
        path: path.to_string(),
        authorization,
        length: length.unwrap_or(0),
        expect_continue,
        knows_merges,
    })
}

fn plan(head: &Head) -> std::result::Result<Action, Reply> {
    let method = head.method.as_str();
    let path = head.path.as_str();
    if path == HEALTH {
        return match method {
            "GET" | "HEAD" => Ok(Action::Health),
            _ => Err(Reply::not_allowed("GET, HEAD")),
        };
    }
    if path == "/refs" {
        return match method {
            "GET" => Ok(Action::ListRefs),
            _ => Err(Reply::not_allowed("GET")),
        };
    }
    if let Some(name) = path.strip_prefix("/refs/") {
        check_ref_name(name).map_err(|e| Reply::error(&e))?;
        return match method {
            "GET" => Ok(Action::GetRef(name.to_string())),
            "POST" => Ok(Action::MoveRef(name.to_string())),
            _ => Err(Reply::not_allowed("GET, POST")),
        };
    }
    if let Some(rest) = path.strip_prefix("/chain/") {
        let (id, limit) = match rest.split_once('/') {
            Some((id, limit)) => (Some(id), limit),
            None if method == "POST" => (None, rest),
            None => return Err(Reply::bad_request("use /chain/<id>/<limit>")),
        };
        let id = id.map(CommitId::from_str).transpose();
        let id = id.map_err(|e| Reply::error(&e))?;
        let limit = parse_length(limit)
            .and_then(|l| usize::try_from(l).ok())
            .filter(|l| (1..=MAX_BATCH).contains(l))
            .ok_or_else(|| Reply::bad_request("the limit must be between 1 and 4096"))?;
        return match (method, id) {
            ("GET", Some(id)) if !head.knows_merges => Ok(Action::Chain(id, limit)),
            ("GET", Some(_)) | ("POST", None) => Ok(Action::History(id, limit)),
            _ => Err(Reply::not_allowed("GET")),
        };
    }
    let batch = match path {
        "/objects" => Some(Action::WriteObjects),
        "/objects/has" => Some(Action::HasObjects),
        "/objects/batch" => Some(Action::ReadObjects),
        _ => None,
    };
    if let Some(action) = batch {
        return match method {
            "POST" => Ok(action),
            _ => Err(Reply::not_allowed("POST")),
        };
    }
    if let Some(id) = path.strip_prefix("/objects/") {
        let id = CommitId::from_str(id).map_err(|e| Reply::error(&e))?;
        return match method {
            "HEAD" => Ok(Action::HasObject(id)),
            "GET" => Ok(Action::GetObject(id)),
            "PUT" => Ok(Action::PutObject(id)),
            _ => Err(Reply::not_allowed("HEAD, GET, PUT")),
        };
    }
    Err(Reply::text(404, "NotFound\nunknown path"))
}

/// Why a ref does not move.
enum Refused {
    Error(Error),
    /// The check has not come to an answer.
    CheckFailed,
    /// The repository has lost this commit, on which the pushed one builds.
    Lost(String),
}

impl From<Error> for Refused {
    fn from(e: Error) -> Refused {
        Refused::Error(e)
    }
}

/// Moves ref `name` to the stored commit `id` if that is a fast-forward and the check accepts it.
fn move_ref(shared: &Shared, name: &str, id: CommitId) -> std::result::Result<CommitId, Refused> {
    let repo = &shared.repo;
    let Some(Check(check)) = &shared.check else {
        return Ok(Repository::fast_forward(repo, name, id)?);
    };
    let (mut before, mut after) = (None, None);
    let moved = Repository::fast_forward_if(repo, name, id, |held| {
        let (held, next) = shared.load(held, id).map_err(|e| match e {
            // As long as the commit itself is there, no garbage collection was faster than the push.
            Error::CommitNotFound(lost) if repo.contains(id) => Refused::Lost(lost),
            e => Refused::Error(e),
        })?;
        let answer = catch_unwind(AssertUnwindSafe(|| check(name, held.as_ref(), &next)));
        (before, after) = (held, Some(next));
        match answer {
            Ok(Ok(())) => Ok(()),
            Ok(Err(reason)) => Err(Refused::Error(Error::PushRejected {
                name: name.into(),
                reason,
            })),
            Err(_) => Err(Refused::CheckFailed),
        }
    });
    if let Some(tip) = if moved.is_ok() { after } else { before } {
        shared.settle(name, tip);
    }
    moved
}

fn execute(action: Action, body: &[u8], shared: &Shared) -> Result<Reply> {
    let repo = &shared.repo;
    match action {
        // The cause of a failure stays in the server: anybody may ask.
        Action::Health => Ok(match repo.check() {
            Ok(()) => Reply::text(200, "ok\n"),
            Err(_) => Reply::text(503, "Unavailable\n"),
        }),
        Action::ListRefs => {
            let mut text = String::new();
            for (name, id) in repo.refs()? {
                text.push_str(&format!("{name} {id}\n"));
            }
            Ok(Reply::text(200, text))
        }
        Action::GetRef(name) => Ok(match repo.get_ref(&name)? {
            Some(id) => Reply::text(200, format!("{id}\n")),
            None => Reply::error(&Error::RefNotFound(name)),
        }),
        Action::MoveRef(name) => {
            let id = parse_id(body, "request")?;
            if !repo.try_contains(id)? {
                return Err(Error::CommitNotFound(id.to_string()));
            }
            let moved = match move_ref(shared, &name, id) {
                Ok(id) => Ok(id),
                Err(Refused::Error(e)) => Err(e),
                Err(Refused::CheckFailed) => {
                    let why = "the check of the server failed; the ref has not moved";
                    return Ok(Reply::failure(wire::IO, why));
                }
                // (Not that a commit is missing: the client would send again what the server has.)
                Err(Refused::Lost(lost)) => {
                    let why = format!(
                        "the server has lost commit {lost}, on which the pushed one builds, so it cannot \
                         check it; the ref has not moved (`verify` finds and `repair` mends such damage)"
                    );
                    return Ok(Reply::failure(wire::IO, why));
                }
            };
            // The path of the repository stays on the server, but the client may know which ref or
            // lock file in it is in the way.
            if let Err(e) = &moved
                && let Some(why) = refusal(e)
            {
                return Ok(Reply::failure(wire::NESTED_REF, why));
            }
            if let Err(Error::Locked(lock)) = &moved
                && let Some(lock) = name_below(repo.path(), Path::new(lock))
            {
                return Ok(Reply::failure(wire::LOCKED, lock));
            }
            moved.map(|id| Reply::text(200, format!("{id}\n")))
        }
        Action::Chain(id, limit) => {
            let (chain, next) = repo.ancestors(id, limit)?;
            let mut text = String::with_capacity(65 * (chain.len() + 1));
            for c in chain {
                text.push_str(&format!("{c}\n"));
            }
            if let Some(next) = next {
                text.push_str(&format!("next {next}\n"));
            }
            Ok(Reply::text(200, text))
        }
        Action::History(start, limit) => {
            let starts = match start {
                Some(id) => vec![id],
                None => parse_id_lines(body)?,
            };
            if starts.len() > limit {
                return Err(Error::InvalidArgument(format!(
                    "at most {limit} commit IDs for a page of {limit} commits"
                )));
            }
            let mut text = String::new();
            for (c, links) in repo.remote_chains(&starts, limit)? {
                text.push_str(&c.to_string());
                for link in links.iter() {
                    text.push_str(&format!(" {link}"));
                }
                text.push('\n');
            }
            Ok(Reply::text(200, text))
        }
        Action::HasObjects => {
            let present = repo.remote_has(&parse_id_lines(body)?)?;
            let mut flags: String = present.iter().map(|&p| if p { '1' } else { '0' }).collect();
            flags.push('\n');
            Ok(Reply::text(200, flags))
        }
        Action::ReadObjects => {
            let objects = repo.remote_read(&parse_id_lines(body)?)?;
            let mut out = Vec::new();
            for bytes in &objects {
                put_frame(&mut out, None, bytes);
            }
            Ok(Reply::bytes(200, out))
        }
        Action::WriteObjects => {
            let frames = frames(body, true)?;
            let objects = frames
                .iter()
                .map(|(id, bytes)| (id.expect("frames with IDs"), &bytes[..]));
            repo.receive_objects(&objects.collect::<Vec<_>>())?;
            Ok(Reply::text(201, format!("{}\n", frames.len())))
        }
        Action::HasObject(id) => Ok(if repo.try_contains(id)? {
            Reply::text(200, "")
        } else {
            Reply::error(&Error::CommitNotFound(id.to_string()))
        }),
        Action::GetObject(id) => repo.object_bytes(id).map(|bytes| Reply::bytes(200, bytes)),
        Action::PutObject(id) => repo.receive_object(id, body).map(|()| Reply::text(201, "")),
    }
}
