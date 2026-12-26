//! Replication over HTTP between machines: [`RepositoryServer`] serves a [`Repository`], and a
//! [`RemoteRepository`] (an `http://` URL) is a [`Remote`] that [`Repository::push`],
//! [`Repository::fetch`], [`Repository::pull`] and [`Repository::clone_from`] accept like a
//! local repository.
//!
//! # Protocol
//!
//! HTTP/1.1, one request per connection, bodies with `Content-Length`:
//!
//! | Request | Response |
//! |---|---|
//! | `GET /refs` | `200`: one `name id` line per ref |
//! | `GET /refs/<name>` | `200` with the commit ID, or `404` |
//! | `POST /refs/<name>` with a commit ID | the ref fast-forwards to the stored commit (compare-and-swap under the server's lock): `200`, `404` or `409` |
//! | `GET /chain/<id>/<limit>` | `200`: `id` and up to `limit - 1` of its ancestors (`limit` at most 4096), newest first, one per line, then `next <id>` (the parent of the last one) unless the root was listed |
//! | `POST /objects/has` with commit IDs, one per line (at most 4096) | `200`: `1` (stored) or `0` for each ID, in order |
//! | `POST /objects/batch` with commit IDs, one per line (at most 4096) | `200`: their objects in order, each an 8-byte little-endian length followed by the bytes; the objects stop once they total 64 MiB or more (at least one is sent, and the last can take the total past 64 MiB) |
//! | `POST /objects` with objects, each a 32-byte commit ID, an 8-byte little-endian length and the bytes | `201` once all are stored, in order, each checked as for `PUT /objects/<id>` |
//! | `HEAD /objects/<id>` | `200` if the commit is stored, else `404` |
//! | `GET /objects/<id>` | `200` with the commit object |
//! | `PUT /objects/<id>` with a commit object | `201` once stored; the content must hash to `id`, decode as a commit object, and its parent must be stored (`400`, `404`) |
//!
//! Clients use the batch requests: replication lists the source's history in pages of 16, 32,
//! ... commits, doubling up to 4096, until it reaches a commit the destination stores, then
//! copies the missing commits ancestors first in batches of at most 4096 objects (uploads within
//! 64 MiB, objects and framing included, unless one object is larger). Each page and each batch
//! is a request, so the number of requests grows with the history copied: 9 pages for the first
//! 8,176 commits and one per further 4,096, and at least one batch per 4,096 commits or 64 MiB.
//!
//! Error bodies are text: the error kind on the first line, its fields on the following lines;
//! clients turn them back into the [`Error`] the server saw (`NotFastForward`, `RefConflict`,
//! `CommitNotFound`, `RefNotFound`, `InvalidFormat`, `InvalidArgument`, `Locked`). With a
//! token, every request needs `Authorization: Bearer <token>` (`401` otherwise). The server
//! checks the token, the path and the declared size before it reads a body (uploads of 1 MiB or
//! more wait for `100 Continue`), and accepts at most 64 connections at a time (`503`; clients
//! retry it, and connections that break before the response is complete, up to five attempts), 16 KiB of request headers sent within 30 seconds, bodies of 4 GiB for
//! uploads, 4096 IDs for the lists and 1 KiB otherwise; it drops connections idle for 60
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
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::repo::{BATCH_BYTES, CommitId, MAX_BATCH, Remote, Repository, check_ref_name};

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
/// Socket read and write timeout of the server.
const SERVER_TIMEOUT: Duration = Duration::from_secs(60);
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
/// Attempts of a request that the server turned away as busy, or whose connection broke before
/// the response was complete, with doubling pauses from 50 ms.
const RETRY_ATTEMPTS: u32 = 5;

fn io_err(target: &str, e: io::Error) -> Error {
    Error::Io {
        path: target.to_string(),
        message: e.to_string(),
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

/// Compares in time independent of where the inputs differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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
            "body shorter than Content-Length",
        ));
    }
    Ok(body)
}

fn parse_length(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) || value.len() > 19 {
        return None;
    }
    value.parse().ok()
}

/// Whether a status line is that of an interim (`1xx`) response.
fn is_interim(status_line: &str) -> bool {
    let mut parts = status_line.split_whitespace();
    parts.next().is_some_and(|v| v.starts_with("HTTP/1."))
        && parts
            .next()
            .is_some_and(|code| code.len() == 3 && code.starts_with('1'))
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

    /// Connection, read and write timeout of every request (default 30 seconds).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The URL, without the token.
    pub fn url(&self) -> String {
        format!("http://{}{}", self.authority, self.prefix)
    }

    fn connect(&self) -> Result<TcpStream> {
        let url = self.url();
        let addrs = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| io_err(&url, e))?;
        let mut last = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, self.timeout) {
                Ok(stream) => {
                    stream
                        .set_read_timeout(Some(self.timeout))
                        .and_then(|()| stream.set_write_timeout(Some(self.timeout)))
                        .and_then(|()| stream.set_nodelay(true))
                        .map_err(|e| io_err(&url, e))?;
                    return Ok(stream);
                }
                Err(e) => last = e,
            }
        }
        Err(io_err(&url, last))
    }

    /// Sends one request and returns the status and body. Every request of the protocol is
    /// idempotent, so it is sent again (with doubling pauses) while the server reports that it
    /// is busy or the connection breaks before the response is complete.
    fn request(&self, method: &str, path: &str, body: &[u8]) -> Result<(u16, Vec<u8>)> {
        let mut pause = Duration::from_millis(50);
        let mut attempt = 1;
        loop {
            let last = attempt == RETRY_ATTEMPTS;
            match self.request_once(method, path, body) {
                Ok((503, reply)) if reply.starts_with(b"Busy") && !last => {}
                Ok(done) => return Ok(done),
                Err(Failure::Broken(_)) if !last => {}
                Err(Failure::Broken(e) | Failure::Final(e)) => return Err(e),
            }
            thread::sleep(pause);
            pause *= 2;
            attempt += 1;
        }
    }

    fn request_once(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> std::result::Result<(u16, Vec<u8>), Failure> {
        let url = self.url();
        let expect = body.len() >= EXPECT_THRESHOLD;
        let mut head = format!(
            "{method} {}{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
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
        let mut writer = &stream;
        // Small requests leave in one write; large ones wait for the server's go-ahead.
        let mut message = head.into_bytes();
        if !expect {
            message.extend_from_slice(body);
        }
        let mut written = writer.write_all(&message).and_then(|()| writer.flush());
        let mut reader = BufReader::new(&stream);
        // A final response that arrived instead of `100 Continue`.
        let mut early = None;
        if written.is_ok() && expect {
            early = self.await_continue(&stream, &mut reader)?;
            if early.is_none() {
                written = writer.write_all(body).and_then(|()| writer.flush());
            }
        }
        // A server may answer and close before it has read the whole request (a wrong token, a
        // body that is too large): its reply explains the failed write.
        let first = match early {
            Some(line) => line,
            None => read_line(&mut reader, MAX_LINE)
                .map_err(|e| Failure::io(&url, written.err().unwrap_or(e)))?,
        };
        self.read_response(&mut reader, method, first)
    }

    /// After `Expect: 100-continue`: waits up to [`EXPECT_WAIT`] for the server. Returns `None`
    /// to send the body (after `100 Continue`, or if nothing arrived), or the status line of the
    /// final response the server sent instead.
    fn await_continue(
        &self,
        stream: &TcpStream,
        reader: &mut BufReader<&TcpStream>,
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

    /// Reads the rest of a response whose first status line is `first` (skipping interim `1xx`
    /// responses) and returns the status and body.
    fn read_response(
        &self,
        reader: &mut BufReader<&TcpStream>,
        method: &str,
        first: String,
    ) -> std::result::Result<(u16, Vec<u8>), Failure> {
        let url = self.url();
        let bad = |why: &str| {
            Failure::Final(Error::Io {
                path: url.clone(),
                message: format!("invalid HTTP response: {why}"),
            })
        };
        let broken = |e: io::Error| Failure::io(&url, e);
        let mut status_line = first;
        while is_interim(&status_line) {
            skip_headers(reader).map_err(broken)?;
            status_line = read_line(reader, MAX_LINE).map_err(broken)?;
        }
        let mut parts = status_line.split_whitespace();
        let status = match (parts.next(), parts.next()) {
            (Some(v), Some(code)) if v.starts_with("HTTP/1.") => {
                code.parse::<u16>().map_err(|_| bad("status code"))?
            }
            _ => return Err(bad("status line")),
        };
        let mut length = None;
        let mut total = 0;
        loop {
            let line = read_line(reader, MAX_LINE).map_err(broken)?;
            total += line.len();
            if total > MAX_HEADERS {
                return Err(bad("headers too large"));
            }
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                length = Some(parse_length(value).ok_or_else(|| bad("Content-Length"))?);
            }
        }
        let body = match (method, length) {
            ("HEAD", _) => Vec::new(),
            (_, Some(len)) if len <= MAX_BODY => read_body(reader, len).map_err(broken)?,
            (_, Some(_)) => return Err(bad("body too large")),
            (_, None) => {
                let mut body = Vec::new();
                reader
                    .take(MAX_BODY)
                    .read_to_end(&mut body)
                    .map_err(broken)?;
                body
            }
        };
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
            (404, "CommitNotFound") => Error::CommitNotFound(field(0)),
            (404, "RefNotFound") => Error::RefNotFound(field(0)),
            (409, "NotFastForward") => Error::NotFastForward {
                name: field(0),
                current: field(1),
                new: field(2),
            },
            (409, "RefConflict") => Error::RefConflict {
                name: field(0),
                expected: optional(1),
                actual: optional(2),
            },
            (400, "InvalidFormat") => Error::InvalidFormat(fields.join("\n")),
            (400, "InvalidArgument") => Error::InvalidArgument(fields.join("\n")),
            (503, "Locked") => Error::Locked(field(0)),
            (401, _) => Error::Io {
                path: self.url(),
                message: "the server refused the request: missing or wrong token".into(),
            },
            _ => Error::Io {
                path: self.url(),
                message: format!(
                    "HTTP {status}: {}",
                    text.lines().take(2).collect::<Vec<_>>().join(": ")
                ),
            },
        }
    }

    fn expect(&self, method: &str, path: &str, body: &[u8], ok: &[u16]) -> Result<Vec<u8>> {
        let (status, body) = self.request(method, path, body)?;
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
        }
    }

    /// A reply holding one commit ID.
    fn reply_id(&self, body: &[u8]) -> Result<CommitId> {
        std::str::from_utf8(body)
            .ok()
            .and_then(|text| CommitId::from_str(text.trim()).ok())
            .ok_or_else(|| self.unexpected("the body is not a commit ID"))
    }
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

impl Remote for RemoteRepository {
    fn remote_chain(
        &self,
        id: CommitId,
        limit: usize,
    ) -> Result<(Vec<CommitId>, Option<CommitId>)> {
        let limit = limit.clamp(1, MAX_BATCH);
        let body = self.expect("GET", &format!("/chain/{id}/{limit}"), &[], &[200])?;
        let malformed = || self.unexpected("malformed history listing");
        let text = String::from_utf8(body).map_err(|_| malformed())?;
        let mut chain = Vec::new();
        let mut next = None;
        for line in text.lines().filter(|l| !l.is_empty()) {
            if next.is_some() {
                return Err(malformed());
            }
            match line.strip_prefix("next ") {
                Some(after) => next = Some(CommitId::from_str(after).map_err(|_| malformed())?),
                None => chain.push(CommitId::from_str(line).map_err(|_| malformed())?),
            }
        }
        Ok((chain, next))
    }

    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(ids.len());
        for part in ids.chunks(MAX_BATCH) {
            let body = self.expect("POST", "/objects/has", &id_lines(part), &[200])?;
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
        let body = self.expect("POST", "/objects/batch", &id_lines(ids), &[200])?;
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
            self.expect("POST", "/objects", &body, &[200, 201])?;
            rest = &rest[count..];
        }
        Ok(())
    }

    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>> {
        check_ref_name(name)?;
        let (status, body) = self.request("GET", &format!("/refs/{name}"), &[])?;
        match status {
            200 => self.reply_id(&body).map(Some),
            404 if body.starts_with(b"RefNotFound") => Ok(None),
            _ => Err(self.error(status, &body)),
        }
    }

    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>> {
        let body = self.expect("GET", "/refs", &[], &[200])?;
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
        let body = self.expect(
            "POST",
            &format!("/refs/{name}"),
            id.to_string().as_bytes(),
            &[200],
        )?;
        self.reply_id(&body)
    }
}

/// State shared by the accepting thread and the connection threads.
struct Shared {
    repo: Repository,
    token: Option<String>,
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

impl Shared {
    fn connections(&self) -> MutexGuard<'_, Connections> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a new connection; `None` if the server is full.
    fn open(&self, stream: &TcpStream) -> Option<u64> {
        let mut c = self.connections();
        if c.open.len() >= MAX_CONNECTIONS {
            return None;
        }
        let id = c.next;
        c.next += 1;
        c.open.insert(id, (stream.try_clone().ok(), false));
        Some(id)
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

    fn close(&self, id: u64) {
        self.connections().open.remove(&id);
        self.ended.notify_all();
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
            .field("token", &self.shared.token.as_ref().map(|_| "<hidden>"))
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
        if let Some(t) = &token {
            check_token(t)?;
        }
        let listener = TcpListener::bind(addr).map_err(|e| io_err("server address", e))?;
        let addr = listener
            .local_addr()
            .map_err(|e| io_err("server address", e))?;
        let shared = Arc::new(Shared {
            repo,
            token,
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
    /// lock files included. Returns whether they all completed in time.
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
            c = match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return false;
                    }
                    self.shared
                        .ended
                        .wait_timeout(c, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .shared
                    .ended
                    .wait(c)
                    .unwrap_or_else(PoisonError::into_inner),
            };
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
        let Some(id) = shared.open(&stream) else {
            refuse_busy(&stream);
            continue;
        };
        let worker = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("chronograph-connection".into())
            .spawn(move || {
                serve_connection(&stream, &worker, id);
                worker.close(id);
            });
        if spawned.is_err() {
            shared.close(id);
        }
    }
}

/// Answers `503 Busy` on the accepting thread without blocking it: discards only what the
/// client has already sent (so that closing does not reset the connection before it reads the
/// reply), then closes.
fn refuse_busy(stream: &TcpStream) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = respond(
        stream,
        "GET",
        Reply::text(503, "Busy\ntoo many connections"),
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
}

/// What a request asks for, decided from its head before its body is read.
enum Action {
    ListRefs,
    GetRef(String),
    MoveRef(String),
    Chain(CommitId, usize),
    HasObjects,
    ReadObjects,
    WriteObjects,
    HasObject(CommitId),
    GetObject(CommitId),
    PutObject(CommitId),
}

impl Action {
    /// The largest body the action accepts.
    fn body_limit(&self) -> u64 {
        match self {
            Action::WriteObjects | Action::PutObject(_) => MAX_BODY,
            Action::HasObjects | Action::ReadObjects => 65 * MAX_BATCH as u64,
            _ => MAX_SMALL_BODY,
        }
    }
}

/// Reads from the connection, giving up once `deadline` (if any) has passed.
struct DeadlineReader<'a> {
    stream: &'a TcpStream,
    deadline: Option<Instant>,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let timeout = match self.deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "deadline passed"));
                }
                left.min(SERVER_TIMEOUT)
            }
            None => SERVER_TIMEOUT,
        };
        self.stream.set_read_timeout(Some(timeout))?;
        let mut stream = self.stream;
        stream.read(buf)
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

    /// The reply for an error of the repository: its kind and the fields clients rebuild.
    fn error(e: &Error) -> Reply {
        match e {
            Error::CommitNotFound(id) => Reply::text(404, format!("CommitNotFound\n{id}")),
            Error::RefNotFound(name) => Reply::text(404, format!("RefNotFound\n{name}")),
            Error::NotFastForward { name, current, new } => {
                Reply::text(409, format!("NotFastForward\n{name}\n{current}\n{new}"))
            }
            Error::RefConflict {
                name,
                expected,
                actual,
            } => Reply::text(
                409,
                format!(
                    "RefConflict\n{name}\n{}\n{}",
                    expected.as_deref().unwrap_or("-"),
                    actual.as_deref().unwrap_or("-")
                ),
            ),
            Error::InvalidFormat(m) => Reply::text(400, format!("InvalidFormat\n{m}")),
            Error::InvalidArgument(m) => Reply::text(400, format!("InvalidArgument\n{m}")),
            Error::Locked(_) => Reply::text(503, "Locked\nthe ref is locked by another writer"),
            // Server-side paths and I/O details stay on the server.
            _ => Reply::text(500, "Io\nthe server could not complete the request"),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

fn respond(mut stream: &TcpStream, method: &str, reply: Reply) -> io::Result<()> {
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
    stream.write_all(&message)?;
    stream.flush()
}

fn serve_connection(stream: &TcpStream, shared: &Shared, id: u64) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(SERVER_TIMEOUT));
    let mut reader = BufReader::new(DeadlineReader {
        stream,
        deadline: Some(Instant::now() + HEAD_DEADLINE),
    });
    let (method, reply, read_all) = handle(stream, &mut reader, shared, id);
    let _ = respond(stream, &method, reply);
    if !read_all {
        reader.get_mut().deadline = Some(Instant::now() + LINGER_TIME);
        linger(stream, &mut reader);
    }
}

/// Answers one request on connection `id`. Returns the method, the reply, and whether the whole
/// request was read. The token, the path and the body size are checked before the body is read.
fn handle(
    stream: &TcpStream,
    reader: &mut BufReader<DeadlineReader<'_>>,
    shared: &Shared,
    id: u64,
) -> (String, Reply, bool) {
    let head = match read_head(reader) {
        Ok(head) => head,
        Err(reply) => return ("GET".into(), reply, false),
    };
    reader.get_mut().deadline = None;
    let method = head.method.clone();
    let rest_read = head.length == 0;
    if let Some(token) = &shared.token {
        let expected = format!("Bearer {token}");
        let given = head.authorization.as_deref().unwrap_or("");
        if !same_secret(given.as_bytes(), expected.as_bytes()) {
            let reply = Reply::text(401, "Unauthorized\nmissing or wrong token");
            return (method, reply, rest_read);
        }
    }
    let action = match plan(&head) {
        Ok(action) => action,
        Err(reply) => return (method, reply, rest_read),
    };
    let limit = action.body_limit();
    if head.length > limit {
        let reply = Reply::text(413, format!("TooLarge\nthe body exceeds {limit} bytes"));
        return (method, reply, false);
    }
    if head.expect_continue && head.length > 0 {
        let mut writer = stream;
        if writer
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .and_then(|()| writer.flush())
            .is_err()
        {
            return (method, Reply::bad_request("connection failed"), false);
        }
    }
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
fn linger(stream: &TcpStream, reader: &mut impl Read) {
    let _ = stream.shutdown(Shutdown::Write);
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
    let mut length = None;
    let mut authorization = None;
    let mut expect_continue = false;
    let mut total = 0;
    loop {
        let header = read_line(reader, MAX_LINE).map_err(|_| bad("unreadable header"))?;
        total += header.len() + 2;
        if total > MAX_HEADERS {
            return Err(bad("headers too large"));
        }
        if header.is_empty() {
            break;
        }
        let (name, value) = header
            .split_once(':')
            .ok_or_else(|| bad("malformed header"))?;
        let name = name.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let len = parse_length(value).ok_or_else(|| bad("invalid Content-Length"))?;
            if length.is_some_and(|l| l != len) {
                return Err(bad("conflicting Content-Length headers"));
            }
            length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(Reply::text(
                501,
                "NotImplemented\nsend a Content-Length instead of a transfer encoding",
            ));
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.trim().to_string());
        } else if name.eq_ignore_ascii_case("expect") {
            expect_continue |= value.trim().eq_ignore_ascii_case("100-continue");
        }
    }
    Ok(Head {
        method: method.to_string(),
        path: path.to_string(),
        authorization,
        length: length.unwrap_or(0),
        expect_continue,
    })
}

fn plan(head: &Head) -> std::result::Result<Action, Reply> {
    let method = head.method.as_str();
    let path = head.path.as_str();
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
        let (id, limit) = rest
            .split_once('/')
            .ok_or_else(|| Reply::bad_request("use /chain/<id>/<limit>"))?;
        let id = CommitId::from_str(id).map_err(|e| Reply::error(&e))?;
        let limit = parse_length(limit)
            .and_then(|l| usize::try_from(l).ok())
            .filter(|l| (1..=MAX_BATCH).contains(l))
            .ok_or_else(|| Reply::bad_request("the limit must be between 1 and 4096"))?;
        return match method {
            "GET" => Ok(Action::Chain(id, limit)),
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
            Repository::fast_forward(repo, &name, id).map(|id| Reply::text(200, format!("{id}\n")))
        }
        Action::Chain(id, limit) => {
            let (chain, next) = repo.remote_chain(id, limit)?;
            let mut text = String::with_capacity(65 * (chain.len() + 1));
            for c in chain {
                text.push_str(&format!("{c}\n"));
            }
            if let Some(next) = next {
                text.push_str(&format!("next {next}\n"));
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
            for (id, bytes) in &frames {
                repo.receive_object(id.expect("frames with IDs"), bytes)?;
            }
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
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"abcd"));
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
