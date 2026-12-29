//! What the tests of every module send requests and read responses with.

use crate::Session;
use crate::json::{Json, parse};

/// Sends `request` and returns the whole response.
pub(crate) fn call(s: &mut Session, request: &str) -> Json {
    parse(&s.handle(request)).expect("responses are valid JSON")
}

/// Sends `request` and returns the `ok` value, failing on an error response.
pub(crate) fn ok(s: &mut Session, request: &str) -> Json {
    let reply = call(s, request);
    match (reply.get("ok"), reply.get("error")) {
        (Some(v), None) => v.clone(),
        _ => panic!("{request} failed: {}", reply.to_text()),
    }
}

/// Sends `request` and returns the `error` object, failing on success.
pub(crate) fn err(s: &mut Session, request: &str) -> Json {
    let reply = call(s, request);
    match reply.get("error") {
        Some(e) => e.clone(),
        None => panic!("{request} unexpectedly succeeded: {}", reply.to_text()),
    }
}

pub(crate) fn int(j: &Json) -> i128 {
    match j {
        Json::Int(i) => *i,
        other => panic!("expected an integer, got {}", other.to_text()),
    }
}

pub(crate) fn text(j: &Json) -> &str {
    match j {
        Json::Str(s) => s,
        other => panic!("expected a string, got {}", other.to_text()),
    }
}
