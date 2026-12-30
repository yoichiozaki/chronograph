//! The requests and replies of a server as HTTP.

use std::fmt;
use std::io::{self, BufRead, Write};
use std::net::TcpStream;
use std::time::Duration;

use super::super::framing::{
    FORMAT_HEADER, MAX_LINE, parse_length, read_line, read_request_headers, says_close, wire,
};
use super::super::paced::Paced;
use crate::error::Error;
use crate::repo::MERGE_FORMAT;

#[cfg(doc)]
use super::options::Check;

/// How much of the reason of a [`Check`] clients get, in bytes. They read 64 KiB of an error.
const MAX_REASON: usize = 32 * 1024;

/// The request line and headers of a request.
pub(super) struct Head {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) authorization: Option<String>,
    pub(super) length: u64,
    pub(super) expect_continue: bool,
    /// Whether the client reads the objects of merges.
    pub(super) knows_merges: bool,
    /// Whether the client may send another request on the connection.
    pub(super) keeps: bool,
}

pub(super) fn read_head(reader: &mut impl BufRead) -> std::result::Result<Head, Reply> {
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
    let mut keeps = version == "HTTP/1.1";
    let length = read_request_headers(
        reader,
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
            } else if name.eq_ignore_ascii_case("connection") {
                keeps &= !says_close(value);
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
        keeps,
    })
}

pub(in crate::remote) struct Reply {
    pub(in crate::remote) status: u16,
    content_type: &'static str,
    /// The methods of the path, for `405`.
    allow: Option<&'static str>,
    pub(in crate::remote) body: Vec<u8>,
}

impl Reply {
    pub(super) fn text(status: u16, text: impl Into<String>) -> Reply {
        Reply {
            status,
            content_type: "text/plain; charset=utf-8",
            allow: None,
            body: text.into().into_bytes(),
        }
    }

    pub(super) fn bytes(status: u16, body: Vec<u8>) -> Reply {
        Reply {
            status,
            content_type: "application/octet-stream",
            allow: None,
            body,
        }
    }

    pub(super) fn not_allowed(allow: &'static str) -> Reply {
        Reply {
            allow: Some(allow),
            ..Reply::text(405, format!("MethodNotAllowed\nuse {allow}"))
        }
    }

    pub(super) fn bad_request(why: &str) -> Reply {
        Reply::text(400, format!("BadRequest\n{why}"))
    }

    /// A kind of failure and the fields that clients rebuild the error from.
    pub(in crate::remote) fn failure(
        (status, kind): wire::Kind,
        fields: impl fmt::Display,
    ) -> Reply {
        Reply::text(status, format!("{kind}\n{fields}"))
    }

    /// The reply for an error of the repository.
    pub(in crate::remote) fn error(e: &Error) -> Reply {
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

/// Sends `reply` to a client that takes it without stalling for longer than `wait`, and says whether
/// the connection stays open.
pub(super) fn respond(
    stream: &TcpStream,
    method: &str,
    reply: Reply,
    keep: bool,
    wait: Duration,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: {}\r\n",
        reply.status,
        reason(reply.status),
        reply.content_type,
        if keep { "keep-alive" } else { "close" }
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
