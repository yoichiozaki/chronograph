//! What the client and the server of a repository share: the kinds of failures, lines, headers, bodies,
//! lists of commit IDs, pages of a history and batches of objects.

use std::io::{self, BufRead, Read};
use std::str::FromStr;

use crate::error::{Error, Result};
use crate::repo::{CommitId, Links, MAX_BATCH};

/// The failures that a server reports: the status and the name in the first line of the reply. Clients
/// and servers of other versions know them.
pub(super) mod wire {
    pub type Kind = (u16, &'static str);
    pub const COMMIT_NOT_FOUND: Kind = (404, "CommitNotFound");
    pub const REF_NOT_FOUND: Kind = (404, "RefNotFound");
    pub const NOT_FAST_FORWARD: Kind = (409, "NotFastForward");
    pub const REF_CONFLICT: Kind = (409, "RefConflict");
    pub const NESTED_REF: Kind = (409, "NestedRef");
    pub const PUSH_REJECTED: Kind = (422, "PushRejected");
    pub const INVALID_FORMAT: Kind = (400, "InvalidFormat");
    pub const INVALID_ARGUMENT: Kind = (400, "InvalidArgument");
    pub const LOCKED: Kind = (503, "Locked");
    pub const IO: Kind = (500, "Io");
    pub const FORBIDDEN: Kind = (403, "Forbidden");
}

/// Largest object a server accepts and a client reads.
pub(super) const MAX_BODY: u64 = 1 << 32;
/// Largest request line, status line or header line.
pub(super) const MAX_LINE: usize = 8 * 1024;
/// Largest total size of the headers of a request or a response, with the ends of their lines.
pub(super) const MAX_HEADERS: usize = 16 * 1024;
/// The header by which a client tells the newest format of commit objects that it reads.
pub(super) const FORMAT_HEADER: &str = "Chronograph-Object-Format";

pub(super) fn io_err(target: &str, e: io::Error) -> Error {
    Error::Io {
        path: target.to_string(),
        message: e.to_string(),
        raw_os_error: e.raw_os_error(),
    }
}

/// A token may only contain visible ASCII, so it cannot break the header it travels in.
pub(super) fn check_token(token: &str) -> Result<()> {
    if !token.is_empty() && token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(
            "tokens must be nonempty visible ASCII without spaces".into(),
        ))
    }
}

/// Reads one CRLF- (or LF-) terminated line of at most `limit` bytes, without the terminator.
/// `UnexpectedEof` if the connection closes before the end of the line (so that a request whose
/// response breaks off mid-line is retried), `InvalidData` for a longer line.
pub(super) fn read_line(reader: &mut impl BufRead, limit: usize) -> io::Result<String> {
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

pub(super) fn read_body(reader: &mut impl Read, len: u64) -> io::Result<Vec<u8>> {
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
pub(super) enum Framing {
    Length(u64),
    Chunked,
    /// By closing the connection.
    Close,
}

/// Reads a response body of at most `limit` bytes. `false` if it is longer; then the bytes are its
/// beginning, and the rest is not read.
pub(super) fn read_framed(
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

pub(super) fn parse_length(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) || value.len() > 19 {
        return None;
    }
    value.parse().ok()
}

/// Reads the headers of a request, where a line without a colon is a mistake. Returns the length of
/// the body, and gives every other header to `header`.
pub(super) fn read_request_headers<E>(
    reader: &mut impl BufRead,
    unreadable: impl Fn(io::Error) -> E,
    bad: impl Fn(&str) -> E,
    header: impl FnMut(&str, &str) -> std::result::Result<(), E>,
) -> std::result::Result<Option<u64>, E> {
    let no_colon = || Err(bad("malformed header"));
    read_headers(reader, unreadable, &bad, no_colon, header)
}

/// [`read_request_headers`] for a response, where a line without a colon is passed over.
pub(super) fn read_response_headers<E>(
    reader: &mut impl BufRead,
    unreadable: impl Fn(io::Error) -> E,
    bad: impl Fn(&str) -> E,
    header: impl FnMut(&str, &str) -> std::result::Result<(), E>,
) -> std::result::Result<Option<u64>, E> {
    read_headers(reader, unreadable, bad, || Ok(()), header)
}

fn read_headers<E>(
    reader: &mut impl BufRead,
    unreadable: impl Fn(io::Error) -> E,
    bad: impl Fn(&str) -> E,
    no_colon: impl Fn() -> std::result::Result<(), E>,
    mut header: impl FnMut(&str, &str) -> std::result::Result<(), E>,
) -> std::result::Result<Option<u64>, E> {
    let mut length = None;
    let mut total = 0;
    loop {
        let line = read_line(reader, MAX_LINE).map_err(&unreadable)?;
        total += line.len() + 2;
        if total > MAX_HEADERS {
            return Err(bad("headers too large"));
        }
        if line.is_empty() {
            return Ok(length);
        }
        let Some((name, value)) = line.split_once(':') else {
            no_colon()?;
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let len = parse_length(value).ok_or_else(|| bad("invalid Content-Length"))?;
            if length.is_some_and(|l| l != len) {
                return Err(bad("conflicting Content-Length headers"));
            }
            length = Some(len);
        } else {
            header(name, value)?;
        }
    }
}

/// Whether the value of a `Connection` header says that the connection ends after this message.
pub(super) fn says_close(value: &str) -> bool {
    let mut options = value.split(',');
    options.any(|option| option.trim().eq_ignore_ascii_case("close"))
}

/// Whether a status line is that of an interim (`1xx`) response, which another one follows. `101`
/// is none: what follows it is another protocol, which no client here asks for.
pub(super) fn is_interim(status_line: &str) -> bool {
    let mut parts = status_line.split_whitespace();
    parts.next().is_some_and(|v| v.starts_with("HTTP/1."))
        && parts
            .next()
            .is_some_and(|code| code.len() == 3 && code.starts_with('1') && code != "101")
}

/// Reads header lines up to the blank line that ends them.
pub(super) fn skip_headers(reader: &mut impl BufRead) -> io::Result<()> {
    let mut total = 0;
    loop {
        let line = read_line(reader, MAX_LINE)?;
        total += line.len() + 2;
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

pub(super) fn parse_id(text: &[u8], source: &str) -> Result<CommitId> {
    let text = std::str::from_utf8(text)
        .map_err(|_| Error::InvalidFormat(format!("{source}: a commit ID is not UTF-8")))?;
    CommitId::from_str(text.trim())
}

/// Commit IDs one per line (the body of presence checks and batch reads).
pub(super) fn id_lines(ids: &[CommitId]) -> Vec<u8> {
    let mut out = String::with_capacity(ids.len() * 65);
    for id in ids {
        out.push_str(&id.to_string());
        out.push('\n');
    }
    out.into_bytes()
}

/// Parses [`id_lines`]: at most [`MAX_BATCH`] IDs.
pub(super) fn parse_id_lines(body: &[u8]) -> Result<Vec<CommitId>> {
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
pub(super) fn frames(body: &[u8], with_ids: bool) -> Result<Vec<(Option<CommitId>, &[u8])>> {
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

pub(super) fn put_frame(out: &mut Vec<u8>, id: Option<CommitId>, bytes: &[u8]) {
    if let Some(id) = id {
        out.extend_from_slice(id.as_bytes());
    }
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Reads a page of a history: on each line a commit and the commits it links to.
pub(super) fn parse_page(text: &str) -> Option<Vec<(CommitId, Links)>> {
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
pub(super) fn parse_chain(text: &str) -> Option<Vec<(CommitId, Links)>> {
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
