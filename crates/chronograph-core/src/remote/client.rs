//! The client: a repository served elsewhere as a [`Remote`].

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Ipv6Addr;
use std::str::FromStr;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{process, thread};

#[cfg(doc)]
use super::RepositoryServer;
use super::connect::{Connection, Connector, TcpConnector};
use super::framing::{
    FORMAT_HEADER, Framing, MAX_BODY, MAX_LINE, check_token, frames, id_lines, io_err, is_interim,
    parse_chain, parse_page, put_frame, read_framed, read_line, read_response_headers, says_close,
    skip_headers, wire,
};
use super::paced::{PAUSE, Paced, TOO_SLOW};
use crate::cancel;
use crate::error::{Error, Result};
#[cfg(doc)]
use crate::repo::Repository;
use crate::repo::{
    BATCH_BYTES, CommitId, Links, MAX_BATCH, MERGE_FORMAT, Remote, check_ref_name, history_holds,
};

/// Uploads of at least this size ask the server first (`Expect: 100-continue`).
pub(super) const EXPECT_THRESHOLD: usize = 1 << 20;
/// How long a client waits for the server's go-ahead before sending the body anyway.
const EXPECT_WAIT: Duration = Duration::from_secs(1);
/// Interim (`1xx`) responses a client skips before the final one.
const MAX_INTERIM: usize = 4;

/// Largest body a client reads of a reply that holds commit IDs or presence flags, of the list of
/// refs, and of an error (whose kind and fields come first; the rest is not read).
const MAX_ID_REPLY: u64 = 1 << 20;
const MAX_REF_LIST: u64 = 1 << 28;
const MAX_ERROR_REPLY: u64 = 1 << 16;
/// Attempts of a request that the server turned away as busy, or whose connection broke before
/// the response was complete, with doubling pauses from 50 ms.
const RETRY_ATTEMPTS: u32 = 5;
/// How long a connection may have been idle that takes another request: less than servers and proxies
/// wait for one.
const IDLE_TIME: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(10)
};
/// Connections that are kept for the next requests.
const MAX_IDLE: usize = 4;
/// Some services in front of a site refuse requests that do not say who sends them.
const USER_AGENT: &str = concat!("chronograph/", env!("CARGO_PKG_VERSION"));

/// Why one attempt of a request failed.
pub(super) enum Failure {
    /// The attempt to connect broke, so nothing was sent: worth another attempt.
    Unsent(Error),
    /// The connection broke before the response was complete (reset, aborted, closed early):
    /// worth another attempt.
    Broken(Error),
    /// The same before the first byte of the response, on a connection that had been idle: the server
    /// had closed it or was about to, which says nothing about the next one.
    Stale,
    /// Anything else: the request fails.
    Final(Error),
}

impl Failure {
    pub(super) fn io(target: &str, e: io::Error) -> Failure {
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

/// What a server answered to a request.
struct Answer {
    status: u16,
    body: Vec<u8>,
    /// Whether the server may have got the request before, and carried it out then.
    sent_again: bool,
}

/// The answers of a server; requests are written to what it reads from.
type Reader = BufReader<Paced<Box<dyn Connection>>>;

/// A connection that waits for the next request.
struct Idle {
    reader: Reader,
    since: Instant,
    /// The process that has opened it. One that was forked must not use it, too.
    process: u32,
}

/// Takes out the connections that must not be used any more.
fn expired(idle: &mut Vec<Idle>) -> Vec<Idle> {
    let usable = |idle: &Idle| idle.process == process::id() && idle.since.elapsed() < IDLE_TIME;
    idle.extract_if(.., |idle| !usable(idle)).collect()
}

/// Waits for the first byte of an answer.
fn begins(reader: &mut Reader) -> io::Result<()> {
    loop {
        match reader.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
            Ok([]) => return Err(closed()),
            Ok(_) => return Ok(()),
        }
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed")
}

fn unusable(url: &str, why: &str) -> Error {
    Error::InvalidArgument(format!("{url:?} is not a usable URL: {why}"))
}

/// A repository served by a [`RepositoryServer`], reached over HTTP. A [`Remote`]: pass it to
/// [`Repository::push`], [`Repository::fetch`], [`Repository::pull`] or
/// [`Repository::clone_from`]. Cheap to clone. It keeps up to four idle connections, together with its
/// clones, for the next requests within 10 seconds; requests at the same time have connections of their own.
///
/// The library has no TLS. For `https://` URLs, an application gives it a [`Connector`] that uses the
/// TLS library of its choice. This one shows the parts, but without encryption:
///
/// ```
/// use std::io;
/// use std::time::Duration;
///
/// use chronograph_core::{Connection, Connector, RemoteRepository, TcpConnector};
///
/// #[derive(Default)]
/// struct Unencrypted {
///     tcp: TcpConnector,
/// }
///
/// impl Connector for Unencrypted {
///     fn connect(
///         &self,
///         host: &str,
///         port: u16,
///         timeout: Duration,
///     ) -> io::Result<Box<dyn Connection>> {
///         let stream = self.tcp.open(host, port, timeout)?;
///         // Here a TLS library shakes hands for the name `host`, with the time limits of
///         // `stream.set_read_timeout` and `stream.set_write_timeout`. Its stream goes into a type of
///         // your own, whose `Connection::set_wait` calls the one of the `TcpStream` inside.
///         Ok(Box::new(stream))
///     }
/// }
///
/// let url = "https://graphs.example.org/team";
/// let remote = RemoteRepository::with_connector(url, Unencrypted::default())?;
/// assert_eq!(remote.url(), url);
/// // Without a connector, nothing is sent: there is no TLS that could protect it.
/// assert!(RemoteRepository::new(url).is_err());
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct RemoteRepository {
    /// `http` or `https`.
    scheme: &'static str,
    /// `host[:port]` as written in the URL (the `Host` header).
    authority: String,
    pub(super) host: String,
    pub(super) port: u16,
    connector: Arc<dyn Connector>,
    /// Path prefix without a trailing slash (`""` at the root).
    pub(super) prefix: String,
    token: Option<String>,
    timeout: Duration,
    /// The one used last is at the end.
    idle: Arc<Mutex<Vec<Idle>>>,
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
    /// address in brackets. `InvalidArgument` for anything else, including `https://`, which needs
    /// [`with_connector`](Self::with_connector).
    pub fn new(url: &str) -> Result<RemoteRepository> {
        if url.starts_with("https://") {
            return Err(unusable(
                url,
                "https:// needs a connector with a TLS library: use \
                 RemoteRepository::with_connector",
            ));
        }
        RemoteRepository::reached_by(url, "http", 80, Arc::new(TcpConnector::new()))
    }

    /// The repository served at `url`: `https://host[:port][/prefix]` (port 443 by default), over the
    /// connections of `connector`, which is responsible for TLS (see the example of the type). The
    /// server itself has no TLS: a proxy in front of it has. Everything else is as with
    /// [`new`](Self::new); `http://` is an `InvalidArgument` here.
    pub fn with_connector(
        url: &str,
        connector: impl Connector + 'static,
    ) -> Result<RemoteRepository> {
        RemoteRepository::reached_by(url, "https", 443, Arc::new(connector))
    }

    fn reached_by(
        url: &str,
        scheme: &'static str,
        default_port: u16,
        connector: Arc<dyn Connector>,
    ) -> Result<RemoteRepository> {
        let bad = |why: &str| unusable(url, why);
        let rest = url
            .strip_prefix(scheme)
            .and_then(|rest| rest.strip_prefix("://"))
            .ok_or_else(|| bad(&format!("it must begin with {scheme}://")))?;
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
            None => default_port,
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
            scheme,
            authority: authority.to_string(),
            host: host.to_string(),
            port,
            connector,
            prefix,
            token: None,
            timeout: Duration::from_secs(30),
            idle: Arc::default(),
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
        format!("{}://{}{}", self.scheme, self.authority, self.prefix)
    }

    fn connect(&self) -> std::result::Result<Box<dyn Connection>, Failure> {
        let (host, port, timeout) = (self.host.clone(), self.port, self.timeout);
        let connector = Arc::clone(&self.connector);
        let attempt = move || connector.connect(&host, port, timeout);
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
        stream.map_err(
            |e| match Failure::io(&self.url(), self.connector.failed(e)) {
                Failure::Broken(e) => Failure::Unsent(e),
                other => other,
            },
        )
    }

    /// The connection used last of those that are kept, unless it is too old or has ended, or something has
    /// arrived that nobody asked for: then the one before it.
    ///
    /// Nobody waits for the lock: a process forked at the wrong moment would wait for ever. And
    /// connections are closed without it, because that may run foreign code.
    fn take_idle(&self) -> Option<Reader> {
        loop {
            let (newest, old) = {
                let mut idle = self.idle.try_lock().ok()?;
                let old = expired(&mut idle);
                (idle.pop(), old)
            };
            drop(old);
            let mut reader = newest?.reader;
            let silent = reader.get_mut().read_within(&mut [0], Duration::ZERO);
            if matches!(silent, Ok(None)) {
                return Some(reader);
            }
        }
    }

    /// Keeps a connection for the next request.
    fn keep(&self, reader: Reader) {
        let new = Idle {
            reader,
            since: Instant::now(),
            process: process::id(),
        };
        let old = self.idle.try_lock().ok().map(|mut idle| {
            let mut old = expired(&mut idle);
            idle.push(new);
            if idle.len() > MAX_IDLE {
                old.push(idle.remove(0));
            }
            old
        });
        drop(old);
    }

    /// Sends one request and returns the answer, whose body has at most `limit` bytes if the request
    /// succeeds. Every request of the protocol is idempotent, so it is sent again (with doubling pauses) while the server reports that it
    /// is busy or the connection breaks before the response is complete. A connection that had been idle and
    /// is closed is no attempt.
    fn request(&self, method: &str, path: &str, body: &[u8], limit: u64) -> Result<Answer> {
        let mut pause = Duration::from_millis(50);
        let mut sent_again = false;
        let mut attempt = 1;
        let mut idle = self.take_idle();
        loop {
            let last = attempt == RETRY_ATTEMPTS;
            match self.request_once(idle.take(), method, path, body, limit) {
                Ok((503, reply)) if reply.starts_with(b"Busy") && !last => {}
                Ok((status, body)) => {
                    return Ok(Answer {
                        status,
                        body,
                        sent_again,
                    });
                }
                Err(Failure::Stale) => {
                    sent_again = true;
                    continue;
                }
                Err(Failure::Unsent(_)) if !last => {}
                Err(Failure::Broken(_)) if !last => sent_again = true,
                Err(Failure::Unsent(e) | Failure::Broken(e) | Failure::Final(e)) => return Err(e),
            }
            cancel::sleep(pause);
            pause *= 2;
            attempt += 1;
        }
    }

    /// One attempt, on a connection that has been `idle` or a new one.
    fn request_once(
        &self,
        idle: Option<Reader>,
        method: &str,
        path: &str,
        body: &[u8],
        limit: u64,
    ) -> std::result::Result<(u16, Vec<u8>), Failure> {
        let expect = body.len() >= EXPECT_THRESHOLD;
        let mut head = format!(
            "{method} {}{path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\n\
             Accept-Encoding: identity\r\n{FORMAT_HEADER}: {MERGE_FORMAT}\r\nContent-Length: {}\r\n",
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
        let was_idle = idle.is_some();
        let mut reader = match idle {
            Some(reader) => reader,
            None => BufReader::new(Paced::new(self.connect()?, self.timeout)),
        };
        // Small requests leave in one write; large ones wait for the server's go-ahead.
        let mut message = head.into_bytes();
        let mut later: &[u8] = &[];
        if expect {
            later = body;
        } else {
            message.extend_from_slice(body);
        }
        let (first, sent) = self.exchange(&mut reader, &message, later, was_idle)?;
        let (answer, keeps) = self.read_response(&mut reader, method, &first, limit)?;
        if sent && keeps && reader.buffer().is_empty() {
            self.keep(reader);
        }
        Ok(answer)
    }

    /// Sends a request, whose part `later` waits for the server's go-ahead, and returns the status
    /// line of the final answer and whether the whole request was sent.
    fn exchange(
        &self,
        reader: &mut Reader,
        message: &[u8],
        later: &[u8],
        was_idle: bool,
    ) -> std::result::Result<(String, bool), Failure> {
        let broken = |e: io::Error| Failure::io(&self.url(), e);
        let unanswered = |e: io::Error| {
            if was_idle && e.kind() != io::ErrorKind::TimedOut {
                Failure::Stale
            } else {
                broken(e)
            }
        };
        let mut written = self.send(reader, message);
        if written.is_ok() && !later.is_empty() {
            let mut begin = [0];
            let begun = self.await_answer(reader, &mut begin);
            if begun.map_err(unanswered)? {
                let mut answer = begin.chain(&mut *reader);
                let line = read_line(&mut answer, MAX_LINE).map_err(broken)?;
                if !is_interim(&line) {
                    return Ok((line, false));
                }
                skip_headers(reader).map_err(broken)?;
            }
            written = self.send(reader, later);
        }
        // A server may answer and close before it has read the whole request (a wrong token, a
        // body that is too large): its reply explains the failed write.
        let sent = written.is_ok();
        let why = |e| written.err().unwrap_or(e);
        let mut line = match begins(reader) {
            Ok(()) => read_line(reader, MAX_LINE).map_err(|e| broken(why(e)))?,
            Err(e) => return Err(unanswered(why(e))),
        };
        for _ in 0..MAX_INTERIM {
            if !is_interim(&line) {
                break;
            }
            skip_headers(reader).map_err(broken)?;
            line = read_line(reader, MAX_LINE).map_err(broken)?;
        }
        if is_interim(&line) {
            return Err(self.invalid("too many interim responses"));
        }
        Ok((line, sent))
    }

    /// The failure of a request whose answer is not what HTTP allows.
    fn invalid(&self, why: &str) -> Failure {
        Failure::Final(Error::Io {
            path: self.url(),
            message: format!("invalid HTTP response: {why}"),
            raw_os_error: None,
        })
    }

    /// Writes `bytes`. Afterwards, the server has the whole waiting time for its answer.
    fn send(&self, reader: &mut Reader, bytes: &[u8]) -> io::Result<()> {
        let stream = reader.get_mut();
        stream.grant(self.timeout, true);
        let written = stream.write_all(bytes).and_then(|()| stream.flush());
        stream.grant(self.timeout, true);
        written
    }

    /// After `Expect: 100-continue`: waits up to [`EXPECT_WAIT`] for the first byte of the server, which
    /// goes into `begin`, and returns whether it has arrived.
    fn await_answer(&self, reader: &mut Reader, begin: &mut [u8; 1]) -> io::Result<bool> {
        // Nothing has been read from this connection that is not yet used up.
        let begun = reader.get_mut().read_within(begin, EXPECT_WAIT);
        reader.get_mut().grant(self.timeout, true);
        match begun? {
            None => Ok(false),
            Some(0) => Err(closed()),
            Some(_) => Ok(true),
        }
    }

    /// Reads the rest of a response whose status line is `first`, and returns the status and body, and
    /// whether the connection takes another request.
    fn read_response(
        &self,
        reader: &mut Reader,
        method: &str,
        first: &str,
        limit: u64,
    ) -> std::result::Result<((u16, Vec<u8>), bool), Failure> {
        let bad = |why: &str| self.invalid(why);
        let broken = |e: io::Error| Failure::io(&self.url(), e);
        let mut parts = first.split_whitespace();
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
        let mut keeps = version == "HTTP/1.1";
        let mut location = None;
        let mut encoding = None;
        let length = read_response_headers(reader, broken, bad, |name, value| {
            if name.eq_ignore_ascii_case("transfer-encoding") {
                let known = value.trim().eq_ignore_ascii_case("chunked");
                if chunked || !known || version == "HTTP/1.0" {
                    return Err(bad("unsupported transfer encoding"));
                }
                chunked = true;
            } else if name.eq_ignore_ascii_case("connection") {
                keeps &= !says_close(value);
            } else if name.eq_ignore_ascii_case("location") {
                location = Some(value.trim().to_string());
            } else if name.eq_ignore_ascii_case("content-encoding")
                && !value.trim().eq_ignore_ascii_case("identity")
            {
                encoding = Some(value.trim().to_string());
            }
            Ok(())
        })?;
        let refused = |why: String| {
            Err(Failure::Final(Error::Io {
                path: self.url(),
                message: format!("HTTP {status}: {why}"),
                raw_os_error: None,
            }))
        };
        if let (301 | 302 | 303 | 307 | 308, Some(location)) = (status, location) {
            return refused(format!(
                "the server refers to {location:?}, which is not followed, because the token would go \
                 there, too"
            ));
        }
        if let Some(encoding) = encoding {
            return refused(format!(
                "the answer has the Content-Encoding {encoding:?}, which nobody asked for"
            ));
        }
        let framing = match (chunked, length) {
            // Whoever sent this and whoever reads it could disagree about where it ends.
            (true, Some(_)) => return Err(bad("both Content-Length and Transfer-Encoding")),
            _ if method == "HEAD" || matches!(status, 204 | 304) => Framing::Length(0),
            (true, None) => Framing::Chunked,
            (false, Some(len)) => Framing::Length(len),
            (false, None) => Framing::Close,
        };
        keeps &= framing != Framing::Close;
        if status >= 300 {
            let (body, whole) = read_framed(reader, framing, MAX_ERROR_REPLY).map_err(broken)?;
            return Ok(((status, body), keeps && whole));
        }
        let (body, whole) = match framing {
            Framing::Length(len) if len > limit => (Vec::new(), false),
            _ => read_framed(reader, framing, limit).map_err(broken)?,
        };
        if !whole {
            return Err(bad("body too large"));
        }
        Ok(((status, body), keeps))
    }

    /// The error a server reported, rebuilt from its kind and fields.
    pub(super) fn error(&self, status: u16, body: &[u8]) -> Error {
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
            wire::PUSH_REJECTED => {
                let (name, reason) = fields.split_last().unwrap_or((&"", &[]));
                Error::PushRejected {
                    name: name.to_string(),
                    reason: reason.join("\n"),
                }
            }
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
        let answer = self.request(method, path, body, limit)?;
        if ok.contains(&answer.status) {
            Ok(answer.body)
        } else {
            Err(self.error(answer.status, &answer.body))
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
        let answer = self.request("GET", &format!("/refs/{name}"), &[], MAX_ID_REPLY)?;
        let Answer { status, body, .. } = answer;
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
        let answer = self.request(
            "POST",
            &format!("/refs/{name}"),
            sent.as_bytes(),
            MAX_ID_REPLY,
        );
        let Answer {
            status,
            body,
            sent_again,
        } = answer.map_err(|e| match e {
            Error::Io { path, message, .. } if message == TOO_SLOW => Error::Io {
                path,
                message: format!("{message}; it may still move ref {name:?}"),
                raw_os_error: None,
            },
            e => e,
        })?;
        if status == 200 {
            if self.reply_id(&body)? != id {
                return Err(self.unexpected("the server acknowledged a different commit"));
            }
            return Ok(id);
        }
        let error = self.error(status, &body);
        // A later writer may have built on the first attempt before we retried it.
        if sent_again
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
