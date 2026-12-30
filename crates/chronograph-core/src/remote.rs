//! Replication over HTTP between machines: [`RepositoryServer`] serves a [`Repository`], and a
//! [`RemoteRepository`] (an `http://` URL) is a [`Remote`] that [`Repository::push`],
//! [`Repository::fetch`], [`Repository::pull`] and [`Repository::clone_from`] accept like a
//! local repository.
//!
//! # Protocol
//!
//! HTTP/1.1, one request per connection. The bodies of requests and of the server's answers have a
//! `Content-Length` (clients also take chunked answers and ones that end with the connection,
//! because a proxy may turn one into the other):
//!
//! | Request | Response |
//! |---|---|
//! | `GET /refs` | `200`: one `name id` line per ref |
//! | `GET /refs/<name>` | `200` with the commit ID, or `404` |
//! | `POST /refs/<name>` with a commit ID | the ref fast-forwards to the stored commit (compare-and-swap under the server's lock): `200`, `404` or `409` (also for a new ref nested below another one, or the other way round) |
//! | `GET /chain/<id>/<limit>` | `200`: up to `limit` commits (at most 4096) of the history of `id`, `id` first and the nearest ones first, each on a line with the IDs it links to: `id`, `id parent` or `id parent merged` |
//! | `POST /chain/<limit>` with commit IDs, one per line (at most `limit`) | the same for the histories of several commits together, which are listed first |
//! | `POST /objects/has` with commit IDs, one per line (at most 4096) | `200`: `1` (stored) or `0` for each ID, in order |
//! | `POST /objects/batch` with commit IDs, one per line (at most 4096) | `200`: their objects in order, each an 8-byte little-endian length followed by the bytes; the objects stop once they total 64 MiB or more (at least one is sent, and the last can take the total past 64 MiB) |
//! | `POST /objects` with objects, each a 32-byte commit ID, an 8-byte little-endian length and the bytes | `201` once all are stored, in order, each checked as for `PUT /objects/<id>` |
//! | `HEAD /objects/<id>` | `200` if the commit is stored, else `404` |
//! | `GET /objects/<id>` | `200` with the commit object |
//! | `PUT /objects/<id>` with a commit object | `201` once stored; the content must hash to `id`, decode as a commit object, and the commits it links to must be stored (`400`, `404`) |
//! | `GET /healthz` (also `HEAD`), without a token | `200` if the server can take the request and read its repository, else `503`; nothing more is told |
//!
//! Clients use the batch requests: replication lists the source's history in pages of 16, 32,
//! ... commits, doubling up to 4096, until every line of descent has reached a commit the
//! destination stores, then copies the missing commits in batches of at most 4096 objects, each
//! after those it links to (uploads within 64 MiB, objects and framing included, unless one object
//! is larger). Each page and each batch is a request, so the number of requests grows with the
//! history copied: 9 pages for the first 8,176 commits and one per further 4,096 (a few more after
//! merges, because a page can show again what was on an earlier one), and at least one batch per
//! 4,096 commits or 64 MiB.
//!
//! Every request of a client says which format of commit objects is the newest it reads:
//! `Chronograph-Object-Format: 2`. A client that does not say so does not know merges. It gets the
//! `/chain` that it knows: `id` and up to `limit - 1` of its ancestors from parent to parent, one
//! per line, then `next <id>` (the parent of the last one) unless the root was listed. That is all
//! there is in a history without merges, and it refuses the object of a merge by its format.
//! Clients that know merges take this answer, too, because older servers give it.
//!
//! Error bodies are text: the error kind on the first line, its fields on the following lines;
//! clients turn them back into the [`Error`] the server saw (`NotFastForward`, `RefConflict`,
//! `CommitNotFound`, `RefNotFound`, `InvalidFormat`, `InvalidArgument`, `Locked`, and `NestedRef`,
//! the `Io` of a ref that cannot be created beside another one: `a/b` beside `a`). With a
//! token, every request needs `Authorization: Bearer <token>` (`401` otherwise); a second token
//! may allow reading only (`403` for `POST /refs/<name>`, `POST /objects` and
//! `PUT /objects/<id>`; see [`ServerOptions`]). The server checks the token, the path and the declared size before it reads a body (uploads of 1 MiB or
//! more wait for `100 Continue`), and accepts at most 64 connections at a time (`503`; clients
//! retry it, and connections that break before the response is complete, up to five attempts), 16 KiB of request headers sent within 30 seconds, bodies of 4 GiB for
//! uploads, 4096 IDs for the lists and 1 KiB otherwise. Both sides give up on a peer that stalls:
//! the server waits 60 seconds for data in all, the client its timeout, and every KiB moved earns
//! one second of the waiting time back, so moving `n` KiB takes at most the waiting time and `n`
//! seconds. There is no TLS: serve on a trusted network, or behind a TLS-terminating proxy or an
//! SSH tunnel (the client accepts a path prefix for proxies that route by path).
//!
//! ```
//! use chronograph_core::{Graph, RemoteRepository, Repository, RepositoryServer};
//!
//! let dir = std::env::temp_dir().join(format!("chronograph-remote-doc-{}", std::process::id()));
//! let origin = Repository::init(dir.join("origin"))?;
//! let mut g = Graph::directed();
//! g.add_nodes(["a", "b"])?;
//! origin.publish("main", &g.commit("v1"), None)?;
//!
//! let server = RepositoryServer::start(origin, "127.0.0.1:0", Some("s3cret".into()))?;
//! let remote = RemoteRepository::new(&server.url())?.with_token("s3cret")?;
//! let copy = Repository::clone_from(&remote, dir.join("copy"))?;  // on another machine
//! assert_eq!(copy.checkout("main")?.node_count(), 2);
//! server.stop();
//! # std::fs::remove_dir_all(&dir).ok();
//! # Ok::<(), chronograph_core::Error>(())
//! ```

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::cancel;
use crate::error::{Error, Result};
use crate::repo::{
    BATCH_BYTES, CommitId, Links, MAX_BATCH, MERGE_FORMAT, Remote, Repository, check_ref_name,
    history_holds, name_below, refusal, sha256,
};

/// The failures that a server reports: the status and the name in the first line of the reply. Clients
/// and servers of other versions know them.
mod wire {
    pub type Kind = (u16, &'static str);
    pub const COMMIT_NOT_FOUND: Kind = (404, "CommitNotFound");
    pub const REF_NOT_FOUND: Kind = (404, "RefNotFound");
    pub const NOT_FAST_FORWARD: Kind = (409, "NotFastForward");
    pub const REF_CONFLICT: Kind = (409, "RefConflict");
    pub const NESTED_REF: Kind = (409, "NestedRef");
    pub const INVALID_FORMAT: Kind = (400, "InvalidFormat");
    pub const INVALID_ARGUMENT: Kind = (400, "InvalidArgument");
    pub const LOCKED: Kind = (503, "Locked");
    pub const IO: Kind = (500, "Io");
    pub const FORBIDDEN: Kind = (403, "Forbidden");
}

/// Largest object a server accepts and a client reads.
const MAX_BODY: u64 = 1 << 32;
/// Largest body of the requests other than object uploads.
const MAX_SMALL_BODY: u64 = 1024;
/// Largest request line, status line or header line.
const MAX_LINE: usize = 8 * 1024;
/// Largest total size of the request headers.
const MAX_HEADERS: usize = 16 * 1024;
/// Connections served at the same time; further ones get `503`.
const MAX_CONNECTIONS: usize = 64;
/// How long the server waits for a client that stalls while it sends a body or takes a reply (see
/// [`Paced`]).
const SERVER_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(60)
};
/// Bytes per second that the other side of a connection must keep up (see [`Paced`]).
const MIN_RATE: u32 = 1024;
/// Time a client has to send the request line and headers.
const HEAD_DEADLINE: Duration = Duration::from_secs(30);
/// After a reply sent before the request was read completely, the server reads (and discards)
/// what the client still sends for at most this long and this many bytes before closing, so
/// that the client receives the reply rather than a connection reset.
const LINGER_TIME: Duration = Duration::from_secs(2);
const LINGER_BYTES: usize = 1 << 20;
/// Uploads of at least this size ask the server first (`Expect: 100-continue`).
const EXPECT_THRESHOLD: usize = 1 << 20;
/// How long a client waits for the server's go-ahead before sending the body anyway.
const EXPECT_WAIT: Duration = Duration::from_secs(1);
/// Interim (`1xx`) responses a client skips before the final one.
const MAX_INTERIM: usize = 4;
/// Largest body a client reads of a reply that holds commit IDs or presence flags, of the list of
/// refs, and of an error (whose kind and fields come first; the rest is not read).
const MAX_ID_REPLY: u64 = 1 << 20;
const MAX_REF_LIST: u64 = 1 << 28;
const MAX_ERROR_REPLY: u64 = 1 << 16;
/// The header by which a client tells the newest format of commit objects that it reads.
const FORMAT_HEADER: &str = "Chronograph-Object-Format";
/// Attempts of a request that the server turned away as busy, or whose connection broke before
/// the response was complete, with doubling pauses from 50 ms.
const RETRY_ATTEMPTS: u32 = 5;
/// How long a thread that a token may stop waits for something without a look at it.
const PAUSE: Duration = Duration::from_millis(20);

fn io_err(target: &str, e: io::Error) -> Error {
    Error::Io {
        path: target.to_string(),
        message: e.to_string(),
        raw_os_error: e.raw_os_error(),
    }
}

/// Why one attempt of a request failed.
enum Failure {
    /// The connection broke before the response was complete (reset, aborted, closed early):
    /// worth another attempt.
    Broken(Error),
    /// Anything else: the request fails.
    Final(Error),
}

impl Failure {
    fn io(target: &str, e: io::Error) -> Failure {
        let broken = matches!(
            e.kind(),
            io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof
        );
        if broken {
            Failure::Broken(io_err(target, e))
        } else {
            Failure::Final(io_err(target, e))
        }
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Failure {
        Failure::Final(e)
    }
}

/// A token may only contain visible ASCII, so it cannot break the header it travels in.
fn check_token(token: &str) -> Result<()> {
    if !token.is_empty() && token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(
            "tokens must be nonempty visible ASCII without spaces".into(),
        ))
    }
}

/// The digest by which the server recognizes the `Authorization` header that carries `token`.
/// Digests are compared instead of tokens, so that the time tells neither where a guess is wrong
/// nor how long the token is.
fn credential(token: &str) -> [u8; 32] {
    sha256(format!("Bearer {token}").as_bytes())
}

/// Compares in time independent of where the inputs differ.
fn same_secret(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A connection that gives up on a peer that stalls. A timeout for each read or write alone would
/// let a peer that moves one byte at a time keep its partner busy without end. So a waiting time
/// is granted for all of them together, and every [`MIN_RATE`] bytes moved earn a second of it
/// back: moving `n` bytes takes at most the waiting time and `n / MIN_RATE` seconds.
///
/// On a thread that a token may stop ([`crate::cancel`]), it asks the socket again and again
/// instead of blocking: a timeout in the middle of a wait could leave a Windows socket in an
/// undefined state.
struct Paced<'a> {
    stream: &'a TcpStream,
    /// The waiting time granted, which what is left never exceeds.
    wait: Duration,
    /// Whether bytes earn time; without it, everything has to be over within `wait`.
    earns: bool,
    /// When the peer is given up (`None`: later than an `Instant` can tell).
    deadline: Option<Instant>,
}

impl<'a> Paced<'a> {
    fn new(stream: &'a TcpStream, wait: Duration) -> Paced<'a> {
        let mut paced = Paced {
            stream,
            wait,
            earns: true,
            deadline: None,
        };
        paced.grant(wait, true);
        paced
    }

    /// Grants a new waiting time from now on.
    fn grant(&mut self, wait: Duration, earns: bool) {
        self.wait = wait;
        self.earns = earns;
        self.deadline = Instant::now().checked_add(wait);
    }

    /// How long the next read or write may take.
    fn left(&self) -> io::Result<Duration> {
        let left = self.deadline.map_or(self.wait, |deadline| {
            deadline.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            Err(too_slow())
        } else {
            Ok(left)
        }
    }

    /// Calls `f`, which reads from the socket or writes to it, until the socket is ready for that.
    fn when_ready(&self, mut f: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
        self.stream.set_nonblocking(true)?;
        let begin = Instant::now();
        let outcome = loop {
            match f() {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                done => break done,
            }
            let left = match self.left() {
                Ok(left) => left,
                Err(e) => break Err(e),
            };
            cancel::check();
            // A tenth of the wait at most is due to these pauses.
            let pause = (begin.elapsed() / 10).max(Duration::from_micros(50));
            thread::sleep(pause.min(PAUSE).min(left));
        };
        self.stream.set_nonblocking(false)?;
        outcome
    }

    fn moved(&mut self, bytes: usize) {
        if self.earns {
            let earned = Duration::from_secs(bytes as u64) / MIN_RATE;
            let full = Instant::now().checked_add(self.wait);
            self.deadline = self
                .deadline
                .and_then(|deadline| deadline.checked_add(earned))
                .zip(full)
                .map(|(deadline, full)| deadline.min(full));
        }
    }
}

fn too_slow() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "timed out: the other side stalls or is too slow",
    )
}

/// Platforms report an expired socket timeout in two ways.
fn in_time(result: io::Result<usize>) -> io::Result<usize> {
    result.map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => too_slow(),
        _ => e,
    })
}

/// macOS refuses options (`EINVAL`) for a connection that the other side has reset. The read or write
/// that they are for would have said so. (`set_nonblocking` sets no such option and works in every
/// state.)
fn unless_reset(option: io::Result<()>) -> io::Result<()> {
    option.map_err(|e| match e.kind() {
        io::ErrorKind::InvalidInput => io::ErrorKind::ConnectionReset.into(),
        _ => e,
    })
}

impl Read for Paced<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        let mut stream = self.stream;
        let bytes = if cancel::watched() {
            self.when_ready(|| stream.read(buf))?
        } else {
            unless_reset(stream.set_read_timeout(Some(left)))?;
            in_time(stream.read(buf))?
        };
        self.moved(bytes);
        Ok(bytes)
    }
}

impl Write for Paced<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        // Not more at once than the slowest peer allowed takes in the time left.
        let most = left.as_secs().clamp(1, 64) as usize * MIN_RATE as usize;
        let buf = &buf[..buf.len().min(most)];
        let mut stream = self.stream;
        let bytes = if cancel::watched() {
            self.when_ready(|| stream.write(buf))?
        } else {
            unless_reset(stream.set_write_timeout(Some(left)))?;
            in_time(stream.write(buf))?
        };
        self.moved(bytes);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads one CRLF- (or LF-) terminated line of at most `limit` bytes, without the terminator.
/// `UnexpectedEof` if the connection closes before the end of the line (so that a request whose
/// response breaks off mid-line is retried), `InvalidData` for a longer line.
fn read_line(reader: &mut impl BufRead, limit: usize) -> io::Result<String> {
    let mut line = Vec::new();
    let read = reader.take(limit as u64 + 1).read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed",
        ));
    }
    if line.last() != Some(&b'\n') {
        return Err(if line.len() > limit {
            io::Error::new(io::ErrorKind::InvalidData, "line too long")
        } else {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed in the middle of a line",
            )
        });
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-8"))
}

fn read_body(reader: &mut impl Read, len: u64) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    reader.take(len).read_to_end(&mut body)?;
    if body.len() as u64 != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed in the middle of a body",
        ));
    }
    Ok(body)
}

/// How a response marks the end of its body.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Framing {
    Length(u64),
    Chunked,
    /// By closing the connection.
    Close,
}

/// Reads a response body of at most `limit` bytes. `false` if it is longer; then the bytes are its
/// beginning, and the rest is not read.
fn read_framed(
    reader: &mut impl BufRead,
    framing: Framing,
    limit: u64,
) -> io::Result<(Vec<u8>, bool)> {
    match framing {
        Framing::Length(len) => Ok((read_body(reader, len.min(limit))?, len <= limit)),
        Framing::Chunked => read_chunked(reader, limit),
        Framing::Close => {
            let mut body = Vec::new();
            reader.take(limit + 1).read_to_end(&mut body)?;
            let whole = body.len() as u64 <= limit;
            Ok((body, whole))
        }
    }
}

/// Reads a body in the `chunked` transfer coding (RFC 9112, section 7.1), which servers and
/// proxies may use in any answer to an HTTP/1.1 request, with its trailers; see [`read_framed`].
fn read_chunked(reader: &mut impl BufRead, limit: u64) -> io::Result<(Vec<u8>, bool)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed chunked body");
    let mut body = Vec::new();
    let mut framing = 0;
    loop {
        let line = read_line(reader, MAX_LINE)?;
        // Sizes and extensions may not outweigh the data without end.
        framing += line.len() + 2;
        if framing > MAX_HEADERS + 8 * body.len() {
            return Err(bad());
        }
        let size = line.split(';').next().unwrap_or("").trim();
        if size.is_empty() || size.len() > 16 || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let size = u64::from_str_radix(size, 16).map_err(|_| bad())?;
        if size == 0 {
            skip_headers(reader)?;
            return Ok((body, true));
        }
        if size > limit - body.len() as u64 {
            return Ok((body, false));
        }
        body.append(&mut read_body(reader, size)?);
        if !read_line(reader, 2)?.is_empty() {
            return Err(bad());
        }
    }
}

fn parse_length(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) || value.len() > 19 {
        return None;
    }
    value.parse().ok()
}

/// Both sides agree on the length. Only requests count CRLF towards the header budget
/// and reject a line without a colon.
fn read_headers<E>(
    reader: &mut impl BufRead,
    request: bool,
    unreadable: impl Fn(io::Error) -> E,
    bad: impl Fn(&str) -> E,
    mut header: impl FnMut(&str, &str) -> std::result::Result<(), E>,
) -> std::result::Result<Option<u64>, E> {
    let mut length = None;
    let mut total = 0;
    loop {
        let line = read_line(reader, MAX_LINE).map_err(&unreadable)?;
        total += line.len() + if request { 2 } else { 0 };
        if total > MAX_HEADERS {
            return Err(bad("headers too large"));
        }
        if line.is_empty() {
            return Ok(length);
        }
        let Some((name, value)) = line.split_once(':') else {
            if request {
                return Err(bad("malformed header"));
            }
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let len = parse_length(value).ok_or_else(|| {
                bad(if request {
                    "invalid Content-Length"
                } else {
                    "Content-Length"
                })
            })?;
            if length.is_some_and(|l| l != len) {
                return Err(bad("conflicting Content-Length headers"));
            }
            length = Some(len);
        } else {
            header(name, value)?;
        }
    }
}

/// Whether a status line is that of an interim (`1xx`) response, which another one follows. `101`
/// is none: what follows it is another protocol, which no client here asks for.
fn is_interim(status_line: &str) -> bool {
    let mut parts = status_line.split_whitespace();
    parts.next().is_some_and(|v| v.starts_with("HTTP/1."))
        && parts
            .next()
            .is_some_and(|code| code.len() == 3 && code.starts_with('1') && code != "101")
}

/// Reads header lines up to the blank line that ends them.
fn skip_headers(reader: &mut impl BufRead) -> io::Result<()> {
    let mut total = 0;
    loop {
        let line = read_line(reader, MAX_LINE)?;
        total += line.len();
        if total > MAX_HEADERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
        if line.is_empty() {
            return Ok(());
        }
    }
}

/// Whether data (or the end of the stream) arrives on `stream` within `wait`. Polls without
/// consuming anything; a read timeout could leave a Windows socket in an undefined state.
fn readable_within(stream: &TcpStream, wait: Duration) -> io::Result<bool> {
    stream.set_nonblocking(true)?;
    let start = Instant::now();
    let mut probe = [0u8; 1];
    let outcome = loop {
        match stream.peek(&mut probe) {
            Ok(_) => break Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if start.elapsed() >= wait {
                    break Ok(false);
                }
                cancel::check();
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(e),
        }
    };
    stream.set_nonblocking(false)?;
    outcome
}

/// A repository served by a [`RepositoryServer`], reached over HTTP. A [`Remote`]: pass it to
/// [`Repository::push`], [`Repository::fetch`], [`Repository::pull`] or
/// [`Repository::clone_from`]. Cheap to clone; every operation opens its own connections.
#[derive(Clone)]
pub struct RemoteRepository {
    /// `host[:port]` as written in the URL (the `Host` header).
    authority: String,
    host: String,
    port: u16,
    preferred: Arc<Mutex<Option<SocketAddr>>>,
    /// Path prefix without a trailing slash (`""` at the root).
    prefix: String,
    token: Option<String>,
    timeout: Duration,
}

impl fmt::Debug for RemoteRepository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteRepository")
            .field("url", &self.url())
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

impl RemoteRepository {
    /// The repository served at `url`: `http://host[:port][/prefix]` (port 80 by default). The
    /// host is a name or IPv4 address of ASCII letters, digits, `.`, `-` and `_`, or an IPv6
    /// address in brackets. `InvalidArgument` for anything else, including `https://` (put a
    /// TLS-terminating proxy or an SSH tunnel in front of the server instead).
    pub fn new(url: &str) -> Result<RemoteRepository> {
        let bad = |why: &str| Error::InvalidArgument(format!("{url:?} is not a usable URL: {why}"));
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| bad("only http:// is supported; use a TLS proxy or an SSH tunnel"))?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(bad("missing host, or user information"));
        }
        // The authority travels in the `Host` header, so nothing else may be in it.
        let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
            let (h, after) = inner
                .split_once(']')
                .ok_or_else(|| bad("unclosed IPv6 bracket"))?;
            if h.parse::<Ipv6Addr>().is_err() {
                return Err(bad("brackets hold an IPv6 address"));
            }
            let port = match after {
                "" => None,
                p => Some(p.strip_prefix(':').ok_or_else(|| bad("invalid port"))?),
            };
            (h, port)
        } else {
            let (h, port) = match authority.rsplit_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            };
            let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
            if h.is_empty() || !h.bytes().all(allowed) {
                return Err(bad(
                    "the host may contain only letters, digits, '.', '-' and '_' (an IPv6 address \
                     goes in brackets)",
                ));
            }
            (h, port)
        };
        let port = match port {
            None => 80,
            Some(p) => Some(p)
                .filter(|p| p.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|p| p.parse().ok())
                .ok_or_else(|| bad("invalid port"))?,
        };
        let prefix = path.trim_end_matches('/').to_string();
        if prefix
            .bytes()
            .any(|b| b <= b' ' || b == b'?' || b == b'#' || b >= 0x7f)
        {
            return Err(bad(
                "the path may not contain spaces, '?', '#' or non-ASCII",
            ));
        }
        Ok(RemoteRepository {
            authority: authority.to_string(),
            host: host.to_string(),
            port,
            preferred: Arc::default(),
            prefix,
            token: None,
            timeout: Duration::from_secs(30),
        })
    }

    /// Sends `token` with every request (`Authorization: Bearer <token>`). `InvalidArgument` for
    /// a token with spaces or non-ASCII characters (the server accepts the same tokens).
    pub fn with_token(mut self, token: impl Into<String>) -> Result<Self> {
        let token = token.into();
        check_token(&token)?;
        self.token = Some(token);
        Ok(self)
    }

    /// How long a request waits for the server (default 30 seconds): to accept the connection, and
    /// then for data. A server that sends or takes a little now and then does not extend the time
    /// without end: only every KiB moved earns a second of it back, so a request that moves `n`
    /// KiB fails after the timeout and `n` seconds at the latest.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The URL, without the token.
    pub fn url(&self) -> String {
        format!("http://{}{}", self.authority, self.prefix)
    }

    fn connect(&self) -> Result<TcpStream> {
        let (host, port, timeout) = (self.host.clone(), self.port, self.timeout);
        let preferred = Arc::clone(&self.preferred);
        let attempt = move || connect((host.as_str(), port), timeout, &preferred);
        let stream = if cancel::watched() {
            // Nothing can interrupt an attempt. So another thread makes it, which is left to itself
            // if this one has to stop, and ends with the attempt.
            let (sender, receiver) = mpsc::channel();
            let spawned = thread::Builder::new()
                .name("chronograph-connect".into())
                .spawn(move || sender.send(attempt()));
            spawned.and_then(|_| {
                loop {
                    match receiver.recv_timeout(PAUSE) {
                        Ok(stream) => break stream,
                        Err(RecvTimeoutError::Timeout) => cancel::check(),
                        Err(RecvTimeoutError::Disconnected) => {
                            break Err(io::Error::other("the attempt to connect panicked"));
                        }
                    }
                }
            })
        } else {
            attempt()
        };
        stream.map_err(|e| io_err(&self.url(), e))
    }

    /// Sends one request and returns the status and body (of at most `limit` bytes if the request
    /// succeeds). Every request of the protocol is
    /// idempotent, so it is sent again (with doubling pauses) while the server reports that it
    /// is busy or the connection breaks before the response is complete.
    fn request(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        limit: u64,
    ) -> Result<(u16, Vec<u8>, bool)> {
        let mut pause = Duration::from_millis(50);
        let mut broken = false;
        let mut attempt = 1;
        loop {
            let last = attempt == RETRY_ATTEMPTS;
            match self.request_once(method, path, body, limit) {
                Ok((503, reply)) if reply.starts_with(b"Busy") && !last => {}
                Ok((status, reply)) => return Ok((status, reply, broken)),
                Err(Failure::Broken(_)) if !last => broken = true,
                Err(Failure::Broken(e) | Failure::Final(e)) => return Err(e),
            }
            cancel::sleep(pause);
            pause *= 2;
            attempt += 1;
        }
    }

    fn request_once(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        limit: u64,
    ) -> std::result::Result<(u16, Vec<u8>), Failure> {
        let url = self.url();
        let expect = body.len() >= EXPECT_THRESHOLD;
        let mut head = format!(
            "{method} {}{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\
             {FORMAT_HEADER}: {MERGE_FORMAT}\r\nContent-Length: {}\r\n",
            self.prefix,
            self.authority,
            body.len()
        );
        if let Some(token) = &self.token {
            head.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if expect {
            head.push_str("Expect: 100-continue\r\n");
        }
        head.push_str("\r\n");
        let stream = self.connect()?;
        // Small requests leave in one write; large ones wait for the server's go-ahead.
        let mut message = head.into_bytes();
        if !expect {
            message.extend_from_slice(body);
        }
        let mut written = Paced::new(&stream, self.timeout).write_all(&message);
        let mut reader = BufReader::new(Paced::new(&stream, self.timeout));
        // A final response that arrived instead of `100 Continue`.
        let mut early = None;
        if written.is_ok() && expect {
            early = self.await_continue(&stream, &mut reader)?;
            if early.is_none() {
                written = Paced::new(&stream, self.timeout).write_all(body);
                reader.get_mut().grant(self.timeout, true);
            }
        }
        // A server may answer and close before it has read the whole request (a wrong token, a
        // body that is too large): its reply explains the failed write.
        let first = match early {
            Some(line) => line,
            None => read_line(&mut reader, MAX_LINE)
                .map_err(|e| Failure::io(&url, written.err().unwrap_or(e)))?,
        };
        self.read_response(&mut reader, method, first, limit)
    }

    /// After `Expect: 100-continue`: waits up to [`EXPECT_WAIT`] for the server. Returns `None`
    /// to send the body (after `100 Continue`, or if nothing arrived), or the status line of the
    /// final response the server sent instead.
    fn await_continue(
        &self,
        stream: &TcpStream,
        reader: &mut BufReader<Paced<'_>>,
    ) -> std::result::Result<Option<String>, Failure> {
        let url = self.url();
        if !readable_within(stream, EXPECT_WAIT).map_err(|e| Failure::io(&url, e))? {
            return Ok(None);
        }
        let line = read_line(reader, MAX_LINE).map_err(|e| Failure::io(&url, e))?;
        if !is_interim(&line) {
            return Ok(Some(line));
        }
        skip_headers(reader).map_err(|e| Failure::io(&url, e))?;
        Ok(None)
    }

    /// Reads the rest of a response whose first status line is `first` (skipping up to
    /// [`MAX_INTERIM`] interim `1xx` responses) and returns the status and body.
    fn read_response(
        &self,
        reader: &mut BufReader<Paced<'_>>,
        method: &str,
        first: String,
        limit: u64,
    ) -> std::result::Result<(u16, Vec<u8>), Failure> {
        let url = self.url();
        let bad = |why: &str| {
            Failure::Final(Error::Io {
                path: url.clone(),
                message: format!("invalid HTTP response: {why}"),
                raw_os_error: None,
            })
        };
        let broken = |e: io::Error| Failure::io(&url, e);
        let mut status_line = first;
        let mut interim = 0;
        while is_interim(&status_line) {
            interim += 1;
            if interim > MAX_INTERIM {
                return Err(bad("too many interim responses"));
            }
            skip_headers(reader).map_err(broken)?;
            status_line = read_line(reader, MAX_LINE).map_err(broken)?;
        }
        let mut parts = status_line.split_whitespace();
        let (version, status) = match (parts.next(), parts.next()) {
            (Some(v), Some(code)) if v.starts_with("HTTP/1.") => (v, code),
            _ => return Err(bad("status line")),
        };
        let status = Some(status)
            .filter(|code| code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|code| code.parse::<u16>().ok())
            .filter(|code| (200..600).contains(code))
            .ok_or_else(|| bad("status code"))?;
        let mut chunked = false;
        let length = read_headers(reader, false, broken, bad, |name, value| {
            if name.eq_ignore_ascii_case("transfer-encoding") {
                let known = value.trim().eq_ignore_ascii_case("chunked");
                if chunked || !known || version == "HTTP/1.0" {
                    return Err(bad("unsupported transfer encoding"));
                }
                chunked = true;
            }
            Ok(())
        })?;
        let framing = match (chunked, length) {
            // Whoever sent this and whoever reads it could disagree about where it ends.
            (true, Some(_)) => return Err(bad("both Content-Length and Transfer-Encoding")),
            _ if method == "HEAD" || matches!(status, 204 | 304) => Framing::Length(0),
            (true, None) => Framing::Chunked,
            (false, Some(len)) => Framing::Length(len),
            (false, None) => Framing::Close,
        };
        if status >= 300 {
            let (body, _) = read_framed(reader, framing, MAX_ERROR_REPLY).map_err(broken)?;
            return Ok((status, body));
        }
        let (body, whole) = match framing {
            Framing::Length(len) if len > limit => (Vec::new(), false),
            _ => read_framed(reader, framing, limit).map_err(broken)?,
        };
        if !whole {
            return Err(bad("body too large"));
        }
        Ok((status, body))
    }

    /// The error a server reported, rebuilt from its kind and fields.
    fn error(&self, status: u16, body: &[u8]) -> Error {
        let text = String::from_utf8_lossy(body);
        let mut lines = text.lines();
        let kind = lines.next().unwrap_or("");
        let fields: Vec<&str> = lines.collect();
        let field = |i: usize| fields.get(i).copied().unwrap_or("").to_string();
        let optional = |i: usize| match fields.get(i).copied() {
            None | Some("-") => None,
            Some(v) => Some(v.to_string()),
        };
        match (status, kind) {
            wire::COMMIT_NOT_FOUND => Error::CommitNotFound(field(0)),
            wire::REF_NOT_FOUND => Error::RefNotFound(field(0)),
            wire::NOT_FAST_FORWARD => Error::NotFastForward {
                name: field(0),
                current: field(1),
                new: field(2),
            },
            wire::REF_CONFLICT => Error::RefConflict {
                name: field(0),
                expected: optional(1),
                actual: optional(2),
            },
            wire::NESTED_REF => Error::Io {
                path: self.url(),
                message: fields.join("\n"),
                raw_os_error: None,
            },
            wire::INVALID_FORMAT => Error::InvalidFormat(fields.join("\n")),
            wire::INVALID_ARGUMENT => Error::InvalidArgument(fields.join("\n")),
            wire::LOCKED => {
                // Servers used to say no more than that the ref is locked.
                let lock = Some(field(0)).filter(|lock| lock.ends_with(".lock"));
                let lock = lock.unwrap_or_else(|| "the ref".into());
                Error::Locked(format!("{lock} of {}", self.url()))
            }
            (401, _) => Error::Io {
                path: self.url(),
                message: "the server refused the request: missing or wrong token".into(),
                raw_os_error: None,
            },
            wire::FORBIDDEN => Error::Io {
                path: self.url(),
                message: "the server refused the request: the token allows reading only".into(),
                raw_os_error: None,
            },
            _ => Error::Io {
                path: self.url(),
                raw_os_error: None,
                message: format!(
                    "HTTP {status}: {}",
                    text.lines().take(2).collect::<Vec<_>>().join(": ")
                ),
            },
        }
    }

    fn expect(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        ok: &[u16],
        limit: u64,
    ) -> Result<Vec<u8>> {
        let (status, body, _) = self.request(method, path, body, limit)?;
        if ok.contains(&status) {
            Ok(body)
        } else {
            Err(self.error(status, &body))
        }
    }

    /// The error for a successful reply that the protocol does not allow (for example a web
    /// page served at the URL instead of a repository): a transport failure, like a reply
    /// that is not HTTP.
    fn unexpected(&self, what: &str) -> Error {
        Error::Io {
            path: self.url(),
            message: format!("unexpected response: {what}"),
            raw_os_error: None,
        }
    }

    /// A reply holding one commit ID.
    fn reply_id(&self, body: &[u8]) -> Result<CommitId> {
        std::str::from_utf8(body)
            .ok()
            .and_then(|text| CommitId::from_str(text.trim()).ok())
            .ok_or_else(|| self.unexpected("the body is not a commit ID"))
    }

    /// A reply holding a page of a history, which `parse` reads.
    fn reply_page(
        &self,
        body: &[u8],
        parse: impl Fn(&str) -> Option<Vec<(CommitId, Links)>>,
    ) -> Result<Vec<(CommitId, Links)>> {
        let text = std::str::from_utf8(body).ok();
        text.and_then(parse)
            .ok_or_else(|| self.unexpected("malformed history listing"))
    }
}

/// Prefer the last working address only while the host still resolves to it.
fn connect(
    addresses: impl ToSocketAddrs,
    timeout: Duration,
    preferred: &Mutex<Option<SocketAddr>>,
) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
    let mut addresses: Vec<_> = addresses.to_socket_addrs()?.collect();
    let previous = *preferred.lock().unwrap_or_else(PoisonError::into_inner);
    addresses.sort_by_key(|&addr| Some(addr) != previous);
    for addr in addresses {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                *preferred.lock().unwrap_or_else(PoisonError::into_inner) = Some(addr);
                // (Without it, requests only take longer.)
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn parse_id(text: &[u8], source: &str) -> Result<CommitId> {
    let text = std::str::from_utf8(text)
        .map_err(|_| Error::InvalidFormat(format!("{source}: a commit ID is not UTF-8")))?;
    CommitId::from_str(text.trim())
}

/// Commit IDs one per line (the body of presence checks and batch reads).
fn id_lines(ids: &[CommitId]) -> Vec<u8> {
    let mut out = String::with_capacity(ids.len() * 65);
    for id in ids {
        out.push_str(&id.to_string());
        out.push('\n');
    }
    out.into_bytes()
}

/// Parses [`id_lines`]: at most [`MAX_BATCH`] IDs.
fn parse_id_lines(body: &[u8]) -> Result<Vec<CommitId>> {
    let text = std::str::from_utf8(body)
        .map_err(|_| Error::InvalidArgument("commit IDs must be UTF-8".into()))?;
    let ids = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(CommitId::from_str)
        .collect::<Result<Vec<_>>>()?;
    if ids.len() > MAX_BATCH {
        return Err(Error::InvalidArgument(format!(
            "at most {MAX_BATCH} commit IDs per request"
        )));
    }
    Ok(ids)
}

/// Splits a batch of objects into frames: a 32-byte commit ID (if `with_ids`), an 8-byte
/// little-endian length, and that many bytes.
fn frames(body: &[u8], with_ids: bool) -> Result<Vec<(Option<CommitId>, &[u8])>> {
    let bad = |why: &str| Error::InvalidFormat(format!("malformed object batch: {why}"));
    let mut out = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let id = if with_ids {
            if rest.len() < 32 {
                return Err(bad("truncated commit ID"));
            }
            let mut digest = [0u8; 32];
            digest.copy_from_slice(&rest[..32]);
            rest = &rest[32..];
            Some(CommitId::from_digest(digest))
        } else {
            None
        };
        if rest.len() < 8 {
            return Err(bad("truncated length"));
        }
        let mut len = [0u8; 8];
        len.copy_from_slice(&rest[..8]);
        rest = &rest[8..];
        let len = usize::try_from(u64::from_le_bytes(len))
            .ok()
            .filter(|&l| l <= rest.len())
            .ok_or_else(|| bad("truncated object"))?;
        out.push((id, &rest[..len]));
        rest = &rest[len..];
    }
    Ok(out)
}

fn put_frame(out: &mut Vec<u8>, id: Option<CommitId>, bytes: &[u8]) {
    if let Some(id) = id {
        out.extend_from_slice(id.as_bytes());
    }
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Reads a page of a history: on each line a commit and the commits it links to.
fn parse_page(text: &str) -> Option<Vec<(CommitId, Links)>> {
    let commit = |line: &str| {
        let ids: Result<Vec<CommitId>> = line.split(' ').map(CommitId::from_str).collect();
        let ids = ids.ok().filter(|ids| ids.len() <= 3)?;
        let links = Links {
            parent: ids.get(1).copied(),
            merged: ids.get(2).copied(),
        };
        Some((ids[0], links))
    };
    text.lines().map(commit).collect()
}

/// Reads the page of a server that does not know merges: a commit and its ancestors from parent to
/// parent, one per line, and then `next` with the parent of the last one unless that is the root.
fn parse_chain(text: &str) -> Option<Vec<(CommitId, Links)>> {
    let text = text.trim_end();
    let (listed, next) = match text.rsplit_once("\nnext ") {
        Some((listed, next)) => (listed, Some(CommitId::from_str(next).ok()?)),
        None => (text, None),
    };
    let ids: Result<Vec<CommitId>> = listed.lines().map(CommitId::from_str).collect();
    let ids = ids.ok()?;
    let parents = ids.iter().skip(1).copied().map(Some).chain([next]);
    let links = parents.map(|parent| Links {
        parent,
        merged: None,
    });
    Some(ids.iter().copied().zip(links).collect())
}

impl Remote for RemoteRepository {
    fn remote_chain(&self, id: CommitId, limit: usize) -> Result<Vec<(CommitId, Links)>> {
        let path = format!("/chain/{id}/{}", limit.clamp(1, MAX_BATCH));
        let page = self.expect("GET", &path, &[], &[200], MAX_ID_REPLY)?;
        self.reply_page(&page, |text| match text.split_once('\n') {
            // A commit without links is a root, and then nothing follows it.
            Some((first, rest)) if !first.contains(' ') && !rest.is_empty() => parse_chain(text),
            _ => parse_page(text),
        })
    }

    fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Vec<(CommitId, Links)>> {
        let path = format!("/chain/{}", limit.clamp(1, MAX_BATCH));
        let page = self.expect("POST", &path, &id_lines(ids), &[200], MAX_ID_REPLY)?;
        self.reply_page(&page, parse_page)
    }

    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(ids.len());
        for part in ids.chunks(MAX_BATCH) {
            let ids = id_lines(part);
            let body = self.expect("POST", "/objects/has", &ids, &[200], MAX_ID_REPLY)?;
            let flags = body.trim_ascii();
            if flags.len() != part.len() || !flags.iter().all(|b| matches!(b, b'0' | b'1')) {
                return Err(self.unexpected("malformed presence answer"));
            }
            out.extend(flags.iter().map(|&b| b == b'1'));
        }
        Ok(out)
    }

    fn remote_read(&self, ids: &[CommitId]) -> Result<Vec<Vec<u8>>> {
        let ids = &ids[..ids.len().min(MAX_BATCH)];
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let list = id_lines(ids);
        let body = self.expect("POST", "/objects/batch", &list, &[200], MAX_BODY)?;
        let objects: Vec<Vec<u8>> = frames(&body, false)
            .map_err(|e| match e {
                Error::InvalidFormat(why) => self.unexpected(&why),
                other => other,
            })?
            .into_iter()
            .map(|(_, bytes)| bytes.to_vec())
            .collect();
        if objects.is_empty() || objects.len() > ids.len() {
            return Err(self.unexpected(&format!(
                "a batch read returned {} objects for {} IDs",
                objects.len(),
                ids.len()
            )));
        }
        Ok(objects)
    }

    fn remote_write(&self, objects: &[(CommitId, Vec<u8>)]) -> Result<()> {
        let mut rest = objects;
        while !rest.is_empty() {
            let mut body = Vec::new();
            let mut count = 0;
            for (id, bytes) in rest.iter().take(MAX_BATCH) {
                if count > 0 && body.len() + bytes.len() > BATCH_BYTES {
                    break;
                }
                put_frame(&mut body, Some(*id), bytes);
                count += 1;
            }
            self.expect("POST", "/objects", &body, &[200, 201], MAX_ID_REPLY)?;
            rest = &rest[count..];
        }
        Ok(())
    }

    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>> {
        check_ref_name(name)?;
        let (status, body, _) = self.request("GET", &format!("/refs/{name}"), &[], MAX_ID_REPLY)?;
        match status {
            200 => self.reply_id(&body).map(Some),
            _ if status == wire::REF_NOT_FOUND.0
                && body.starts_with(wire::REF_NOT_FOUND.1.as_bytes()) =>
            {
                Ok(None)
            }
            _ => Err(self.error(status, &body)),
        }
    }

    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>> {
        let body = self.expect("GET", "/refs", &[], &[200], MAX_REF_LIST)?;
        let text =
            String::from_utf8(body).map_err(|_| self.unexpected("the ref list is not UTF-8"))?;
        text.lines()
            .filter(|l| !l.is_empty())
            .map(|line| {
                line.split_once(' ')
                    .filter(|(name, _)| check_ref_name(name).is_ok())
                    .and_then(|(name, id)| Some((name.to_string(), CommitId::from_str(id).ok()?)))
                    .ok_or_else(|| self.unexpected(&format!("malformed ref line {line:?}")))
            })
            .collect()
    }

    fn remote_fast_forward(&self, name: &str, id: CommitId) -> Result<CommitId> {
        check_ref_name(name)?;
        let sent = id.to_string();
        cancel::last_look();
        let (status, body, broken) = self.request(
            "POST",
            &format!("/refs/{name}"),
            sent.as_bytes(),
            MAX_ID_REPLY,
        )?;
        if status == 200 {
            if self.reply_id(&body)? != id {
                return Err(self.unexpected("the server acknowledged a different commit"));
            }
            return Ok(id);
        }
        let error = self.error(status, &body);
        // A later writer may have built on the first attempt before we retried it.
        if broken
            && let Error::NotFastForward {
                name: target,
                current,
                new,
            } = &error
            && target == name
            && new == &sent
            && let Ok(tip) = CommitId::from_str(current)
            && history_holds(self, tip, id)?
        {
            return Ok(id);
        }
        Err(error)
    }
}

/// Who may use a [`RepositoryServer`] (see [`RepositoryServer::start_with`]).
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
}

impl fmt::Debug for ServerOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerOptions")
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("read_token", &self.read_token.as_ref().map(|_| "<hidden>"))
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
}

/// What a request may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Nothing,
    Read,
    Write,
}

/// State shared by the accepting thread and the connection threads.
struct Shared {
    repo: Repository,
    /// The [`credential`]s of the two tokens.
    token: Option<[u8; 32]>,
    read_token: Option<[u8; 32]>,
    stop: AtomicBool,
    /// Set by [`RepositoryServer::drain`]: requests not yet executing are refused.
    draining: AtomicBool,
    connections: Mutex<Connections>,
    /// Notified whenever a connection ends.
    ended: Condvar,
}

/// The connections being served: a handle to cut each one short and whether it is executing
/// its request.
#[derive(Default)]
struct Connections {
    open: HashMap<u64, (Option<TcpStream>, bool)>,
    next: u64,
}

struct Connection {
    shared: Arc<Shared>,
    id: u64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.connections().open.remove(&self.id);
        self.shared.ended.notify_all();
    }
}

impl Shared {
    fn connections(&self) -> MutexGuard<'_, Connections> {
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
    fn open(self: &Arc<Self>, stream: &TcpStream) -> Option<Connection> {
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
    fn begin(&self, id: u64) -> bool {
        let mut c = self.connections();
        if self.draining.load(Ordering::SeqCst) {
            return false;
        }
        if let Some(entry) = c.open.get_mut(&id) {
            entry.1 = true;
        }
        true
    }
}

/// Serves a [`Repository`] over HTTP to [`RemoteRepository`] clients (see the module
/// documentation for the protocol and its limits). Each connection runs on its own thread; the
/// repository's own locking keeps concurrent pushes from clients and local processes safe.
/// Stops when dropped.
pub struct RepositoryServer {
    shared: Arc<Shared>,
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
            read_token: None,
        };
        RepositoryServer::start_with(repo, addr, options)
    }

    /// [`RepositoryServer::start`] with the tokens of `options`, one of which may allow reading
    /// only. `InvalidArgument` if both are the same.
    pub fn start_with(
        repo: Repository,
        addr: impl ToSocketAddrs,
        options: ServerOptions,
    ) -> Result<RepositoryServer> {
        let ServerOptions { token, read_token } = options;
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

struct Reply {
    status: u16,
    content_type: &'static str,
    /// The methods of the path, for `405`.
    allow: Option<&'static str>,
    body: Vec<u8>,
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
    fn failure((status, kind): wire::Kind, fields: impl fmt::Display) -> Reply {
        Reply::text(status, format!("{kind}\n{fields}"))
    }

    /// The reply for an error of the repository.
    fn error(e: &Error) -> Reply {
        match e {
            Error::CommitNotFound(id) => Reply::failure(wire::COMMIT_NOT_FOUND, id),
            Error::RefNotFound(name) => Reply::failure(wire::REF_NOT_FOUND, name),
            Error::NotFastForward { name, current, new } => Reply::failure(
                wire::NOT_FAST_FORWARD,
                format_args!("{name}\n{current}\n{new}"),
            ),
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
    reader: &mut BufReader<Paced<'_>>,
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
    let reply = execute(action, &body, &shared.repo).unwrap_or_else(|e| Reply::error(&e));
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

fn execute(action: Action, body: &[u8], repo: &Repository) -> Result<Reply> {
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
            if !repo.contains(id) {
                return Err(Error::CommitNotFound(id.to_string()));
            }
            let moved = Repository::fast_forward(repo, &name, id);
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
        Action::HasObject(id) => Ok(if repo.contains(id) {
            Reply::text(200, "")
        } else {
            Reply::error(&Error::CommitNotFound(id.to_string()))
        }),
        Action::GetObject(id) => repo.object_bytes(id).map(|bytes| Reply::bytes(200, bytes)),
        Action::PutObject(id) => repo.receive_object(id, body).map(|()| Reply::text(201, "")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;

    #[test]
    fn prefer_the_address_that_answered_but_allow_a_change() {
        let a = TcpListener::bind("127.0.0.1:0").unwrap();
        let b = TcpListener::bind("127.0.0.1:0").unwrap();
        let (a, b_addr) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        let remote = RemoteRepository::new("http://localhost").unwrap();
        let peer = |addresses: &[SocketAddr]| {
            connect(addresses, remote.timeout, &remote.preferred)
                .unwrap()
                .peer_addr()
                .unwrap()
        };
        assert_eq!(peer(&[b_addr]), b_addr);
        assert_eq!(peer(&[a, b_addr]), b_addr);
        drop(b);
        assert_eq!(peer(&[a, b_addr]), a);
    }

    #[test]
    fn a_panicking_worker_returns_its_slot() {
        let dir = std::env::temp_dir().join(format!("chronograph-slot-{}", std::process::id()));
        let repo = Repository::init(&dir).unwrap();
        let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let slot = server.shared.open(&stream).unwrap();
        assert!(server.shared.begin(slot.id));
        assert!(
            thread::spawn(move || {
                let _slot = slot;
                panic!("worker failed");
            })
            .join()
            .is_err()
        );
        assert!(server.shared.connections().open.is_empty());
        assert!(server.drain(Duration::from_secs(5)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wire_errors_keep_their_names_and_fields() {
        let remote = RemoteRepository::new("http://localhost").unwrap();
        for (error, status, text) in [
            (Error::CommitNotFound("c".into()), 404, "CommitNotFound\nc"),
            (Error::RefNotFound("main".into()), 404, "RefNotFound\nmain"),
            (
                Error::NotFastForward {
                    name: "n".into(),
                    current: "a".into(),
                    new: "b".into(),
                },
                409,
                "NotFastForward\nn\na\nb",
            ),
            (
                Error::RefConflict {
                    name: "n".into(),
                    expected: None,
                    actual: Some("b".into()),
                },
                409,
                "RefConflict\nn\n-\nb",
            ),
            (
                Error::InvalidFormat("f\nm".into()),
                400,
                "InvalidFormat\nf\nm",
            ),
            (
                Error::InvalidArgument("a".into()),
                400,
                "InvalidArgument\na",
            ),
            (
                Error::Locked("private".into()),
                503,
                "Locked\nthe ref is locked by another writer",
            ),
            (
                io_err("private", io::Error::other("private")),
                500,
                "Io\nthe server could not complete the request",
            ),
        ] {
            let reply = Reply::error(&error);
            assert_eq!(reply.status, status);
            assert_eq!(reply.body, text.as_bytes());
            let expected = match error {
                Error::Locked(_) => Error::Locked(format!("the ref of {}", remote.url())),
                Error::Io { .. } => Error::Io {
                    path: remote.url(),
                    message: "HTTP 500: Io: the server could not complete the request".into(),
                    raw_os_error: None,
                },
                _ => error,
            };
            assert_eq!(remote.error(status, &reply.body), expected);
        }
        for (kind, fields, text, message) in [
            (
                wire::NESTED_REF,
                "refs/main",
                "NestedRef\nrefs/main",
                "refs/main",
            ),
            (
                wire::FORBIDDEN,
                "the token allows reading only",
                "Forbidden\nthe token allows reading only",
                "the server refused the request: the token allows reading only",
            ),
        ] {
            let reply = Reply::failure(kind, fields);
            assert_eq!(reply.body, text.as_bytes());
            assert_eq!(
                remote.error(reply.status, &reply.body),
                Error::Io {
                    path: remote.url(),
                    message: message.into(),
                    raw_os_error: None,
                }
            );
        }
    }

    #[test]
    fn a_reset_that_an_option_reports_is_worth_another_attempt() {
        let failure =
            |kind: io::ErrorKind| Failure::io("host", unless_reset(Err(kind.into())).unwrap_err());
        let reset = failure(io::ErrorKind::InvalidInput);
        assert!(matches!(reset, Failure::Broken(_)));
        let other = failure(io::ErrorKind::PermissionDenied);
        assert!(matches!(other, Failure::Final(_)));
    }

    #[test]
    fn urls_parse_strictly() {
        let r = RemoteRepository::new("http://example.org:8080/graphs/main/").unwrap();
        assert_eq!(
            (r.host.as_str(), r.port, r.prefix.as_str()),
            ("example.org", 8080, "/graphs/main")
        );
        assert_eq!(r.url(), "http://example.org:8080/graphs/main");
        let v6 = RemoteRepository::new("http://[::1]:9000").unwrap();
        assert_eq!((v6.host.as_str(), v6.port), ("::1", 9000));
        assert_eq!(RemoteRepository::new("http://host").unwrap().port, 80);
        for good in [
            "http://127.0.0.1",
            "http://my_service:9000",
            "http://xn--bcher-kva.example./x",
            "http://[2001:DB8::1]",
            "http://[::ffff:192.0.2.1]:65535",
        ] {
            assert_eq!(RemoteRepository::new(good).unwrap().url(), good);
        }
        for bad in [
            "https://host",
            "host:1",
            "http://",
            "http://:80",
            "http://u@host",
            "http://host:x",
            "http://host:",
            "http://host:+80",
            "http://host:65536",
            "http://[::1",
            "http://[::1]x",
            "http://[::1]:+80",
            "http://[]",
            "http://::1",
            "http://host/a b",
            "http://host/a?b",
            // The host: header injection, queries, fragments, spaces, other characters.
            "http://127.0.0.1\r\nX-Injected",
            "http://127.0.0.1\r\nX-Injected: 1\r\n\r\n:80",
            "http://127.0.0.1?query",
            "http://127.0.0.1#frag",
            "http://127.0.0.1?query/path",
            "http://127.0.0.1 ",
            "http:// 127.0.0.1",
            "http://a b",
            "http://a\tb",
            "http://a\0b",
            "http://a\u{7f}b",
            "http://a%20b",
            "http://a\\b",
            "http://bücher.example",
            // What brackets may not hold.
            "http://[bad host]:80/",
            "http://[127.0.0.1]:80",
            "http://[::1\r\nX-Injected]:80",
            "http://[fe80::1%25eth0]:80",
            "http://a[::1]",
        ] {
            assert!(
                matches!(RemoteRepository::new(bad), Err(Error::InvalidArgument(_))),
                "{bad:?}"
            );
        }
        let shown = format!("{:?}", r.clone().with_token("secret").unwrap());
        assert!(!shown.contains("secret"), "{shown}");
        assert!(r.with_token("a\r\nX: y").is_err());
    }

    #[test]
    fn tokens_and_secrets() {
        assert!(check_token("abc-123_~").is_ok());
        for bad in ["", "a b", "a\r\nX: y", "é"] {
            assert!(check_token(bad).is_err(), "{bad:?}");
        }
        assert!(same_secret(&credential("abc"), &sha256(b"Bearer abc")));
        for other in ["abd", "abcd", "ab", "", "ABC"] {
            assert!(!same_secret(&credential("abc"), &credential(other)));
        }
    }

    /// The server's side of the same rule (its waiting time is 0.5 s in these tests).
    #[test]
    fn clients_that_stall_are_given_up() {
        let dir = std::env::temp_dir().join(format!("chronograph-stall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repository::init(&dir).unwrap();
        // An object that fills every buffer between the server and a client that does not read.
        let mut g = crate::Graph::directed();
        g.add_node(&"x".repeat(32 << 20)).unwrap();
        let id = repo.store(&g.commit("big")).unwrap();
        let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
        let begun = Instant::now();
        // A body that never arrives completely, one byte at a time.
        let mut slow = TcpStream::connect(server.local_addr()).unwrap();
        slow.write_all(b"POST /objects/has HTTP/1.1\r\nContent-Length: 100000\r\n\r\n")
            .unwrap();
        let mut sender = slow.try_clone().unwrap();
        let sending = thread::spawn(move || {
            while sender.write_all(b"a").is_ok() && begun.elapsed() < Duration::from_secs(30) {
                thread::sleep(Duration::from_millis(20));
            }
        });
        let mut answer = [0u8; 12];
        slow.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HTTP/1.1 400");
        drop(slow);
        // A reply that is never read.
        let mut deaf = TcpStream::connect(server.local_addr()).unwrap();
        deaf.write_all(format!("GET /objects/{id} HTTP/1.1\r\n\r\n").as_bytes())
            .unwrap();
        thread::sleep(Duration::from_millis(100));
        while !server.shared.connections().open.is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(20));
        }
        sending.join().unwrap();
        assert!(begun.elapsed() < Duration::from_secs(20));
        drop(deaf);
        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pending_signal_stops_the_request_that_moves_the_ref() {
        let dir = std::env::temp_dir().join(format!("chronograph-signal-{}", std::process::id()));
        let repo = Repository::init(&dir).unwrap();
        repo.publish("main", &crate::Graph::directed().commit("first"), None)
            .unwrap();
        let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
        let remote = RemoteRepository::new(&server.url()).unwrap();
        let pending = std::rc::Rc::new(std::cell::Cell::new(false));
        let signal = pending.clone();
        let result = cancel::run_while(
            &[],
            Duration::from_secs(60),
            move || !signal.get(),
            || {
                cancel::check();
                let id = remote.remote_ref("main").unwrap().unwrap();
                pending.set(true);
                remote.remote_fast_forward("other", id)
            },
        );
        let other = remote.remote_ref("other").unwrap();
        server.stop();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(other, None);
        assert_eq!(result, Err(Error::Cancelled { timed_out: false }));
    }

    /// On a thread that a token may stop, the client waits in another way (see [`Paced`]).
    #[test]
    fn a_cancelled_client_does_not_wait_for_its_server() {
        let dir = std::env::temp_dir().join(format!("chronograph-soon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // The results are those that it has otherwise, also where all buffers are full.
        let mut g = crate::Graph::directed();
        g.add_node(&"x".repeat(8 << 20)).unwrap();
        let big = g.commit("big");
        let local = Repository::init(dir.join("local")).unwrap();
        local.publish("main", &big, None).unwrap();
        let origin = Repository::init(dir.join("origin")).unwrap();
        let server = RepositoryServer::start(origin, "127.0.0.1:0", None).unwrap();
        let remote = RemoteRepository::new(&server.url()).unwrap();
        let copy = cancel::run(&CancelToken::new(), || {
            local.push(&remote, "main")?;
            let missing = remote.remote_ref("other")?;
            assert_eq!(missing, None);
            Repository::clone_from(&remote, dir.join("copy"))?.checkout("main")
        });
        assert_eq!(copy.unwrap().unwrap().to_bytes(), big.to_bytes());

        let soon = |f: &mut dyn FnMut()| {
            let (begun, token) = (Instant::now(), Duration::from_millis(50));
            let stopped = cancel::run(&CancelToken::with_timeout(token), f);
            assert_eq!(stopped, Err(Error::Cancelled { timed_out: true }));
            assert!(begun.elapsed() < Duration::from_secs(5));
        };
        // A server that is busy with a request while it is asked to end.
        let busy = (None, true);
        server.shared.connections().open.insert(u64::MAX, busy);
        let (address, mut server) = (server.local_addr(), Some(server));
        soon(&mut || assert!(server.take().unwrap().drain(Duration::MAX)));
        assert!(TcpListener::bind(address).is_ok());
        // One that takes the connection and nothing else.
        let deaf = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", deaf.local_addr().unwrap());
        let remote = RemoteRepository::new(&url).unwrap();
        soon(&mut || drop(remote.remote_refs()));
        for size in [EXPECT_THRESHOLD - 100, EXPECT_THRESHOLD] {
            let upload = [(CommitId::from_digest([0; 32]), vec![0; size])];
            soon(&mut || drop(remote.remote_write(&upload)));
        }
        // One that stops in the middle of its answer.
        let talking = thread::spawn(move || {
            let mut clients = std::iter::repeat_with(|| deaf.accept().unwrap());
            let (mut client, _) = clients.nth(3).unwrap(); // (The others are gone.)
            let _ = client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc");
            let _ = io::copy(&mut client, &mut io::sink());
        });
        soon(&mut || drop(remote.remote_refs()));
        talking.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lines_and_lengths_are_bounded() {
        let mut ok = io::Cursor::new(b"GET / HTTP/1.1\r\nrest".to_vec());
        assert_eq!(read_line(&mut ok, 64).unwrap(), "GET / HTTP/1.1");
        let mut long = io::Cursor::new(vec![b'a'; 100]);
        assert_eq!(
            read_line(&mut long, 64).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        // A line cut short by the end of the stream is a broken connection, not a long line.
        for cut in [b"HTTP/1.1 2".as_slice(), b"HTTP/1.1 200 OK\r", &[b'a'; 64]] {
            let mut short = io::Cursor::new(cut.to_vec());
            assert_eq!(
                read_line(&mut short, 64).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof,
                "{cut:?}"
            );
        }
        let mut exact = io::Cursor::new([vec![b'a'; 64], b"\n".to_vec()].concat());
        assert_eq!(read_line(&mut exact, 64).unwrap().len(), 64);
        assert_eq!(parse_length(" 42 "), Some(42));
        for bad in ["", "-1", "1e3", "99999999999999999999", "+5"] {
            assert_eq!(parse_length(bad), None, "{bad}");
        }
    }
}
