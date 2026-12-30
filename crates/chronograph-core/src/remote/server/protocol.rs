//! What the requests to a server ask for, and what it does for them.

use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::str::FromStr;

use super::super::framing::{
    MAX_BODY, frames, parse_id, parse_id_lines, parse_length, put_frame, read_body, wire,
};
use super::super::paced::Paced;
use super::connections::{SERVER_TIMEOUT, Shared};
use super::http::{Head, Reply, read_head};
use super::options::{Access, Check, Push};
use crate::error::{Error, Result};
use crate::repo::{CommitId, MAX_BATCH, Remote, Repository, check_ref_name, name_below, refusal};

/// Largest body of the requests other than object uploads.
const MAX_SMALL_BODY: u64 = 1024;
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

/// What came of a request.
pub(super) struct Handled {
    pub(super) method: String,
    pub(super) reply: Reply,
    /// Whether the whole request was read.
    pub(super) read_all: bool,
    /// Whether the client may send another request on the connection.
    pub(super) keeps: bool,
}

/// Answers one request on connection `id`. The token, the path and the body size are checked before the body is read.
pub(super) fn handle(
    stream: &TcpStream,
    reader: &mut BufReader<Paced<&TcpStream>>,
    shared: &Shared,
    id: u64,
) -> Handled {
    let head = match read_head(reader) {
        Ok(head) => head,
        Err(reply) => {
            return Handled {
                method: "GET".into(),
                reply,
                read_all: false,
                keeps: false,
            };
        }
    };
    let (reply, read_all) = answer(stream, reader, shared, id, &head);
    Handled {
        method: head.method,
        reply,
        read_all,
        keeps: head.keeps && read_all,
    }
}

/// The reply to a request, and whether the whole request was read.
fn answer(
    stream: &TcpStream,
    reader: &mut BufReader<Paced<&TcpStream>>,
    shared: &Shared,
    id: u64,
    head: &Head,
) -> (Reply, bool) {
    let rest_read = head.length == 0;
    let (access, user) = shared.access(head.authorization.as_deref());
    if access == Access::Nothing && head.path != HEALTH {
        let reply = Reply::text(401, "Unauthorized\nmissing or wrong token");
        return (reply, rest_read);
    }
    let action = match plan(head) {
        Ok(action) => action,
        Err(reply) => return (reply, rest_read),
    };
    if action.writes() && access != Access::Write {
        let reply = Reply::failure(wire::FORBIDDEN, "the token allows reading only");
        return (reply, rest_read);
    }
    let limit = action.body_limit();
    if head.length > limit {
        let reply = Reply::text(413, format!("TooLarge\nthe body exceeds {limit} bytes"));
        return (reply, false);
    }
    if head.expect_continue && head.length > 0 {
        let go_ahead = b"HTTP/1.1 100 Continue\r\n\r\n";
        if Paced::new(stream, SERVER_TIMEOUT)
            .write_all(go_ahead)
            .is_err()
        {
            return (Reply::bad_request("connection failed"), false);
        }
    }
    reader.get_mut().grant(SERVER_TIMEOUT, true);
    let body = match read_body(reader, head.length) {
        Ok(body) => body,
        Err(_) => return (Reply::bad_request("incomplete body"), false),
    };
    if !shared.begin(id) {
        // Draining: nothing was done; clients retry `Busy`.
        return (Reply::text(503, "Busy\nthe server is shutting down"), true);
    }
    let reply = execute(action, &body, shared, user).unwrap_or_else(|e| Reply::error(&e));
    (reply, true)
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
fn move_ref(
    shared: &Shared,
    name: &str,
    id: CommitId,
    user: Option<&str>,
) -> std::result::Result<CommitId, Refused> {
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
        let push = Push {
            name,
            held: held.as_ref(),
            pushed: &next,
            user,
        };
        let answer = catch_unwind(AssertUnwindSafe(|| check(&push)));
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

/// Does what `user` asks for, who may have no name.
fn execute(action: Action, body: &[u8], shared: &Shared, user: Option<&str>) -> Result<Reply> {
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
            let moved = match move_ref(shared, &name, id, user) {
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
