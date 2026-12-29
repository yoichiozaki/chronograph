//! # Chronograph for WebAssembly
//!
//! A dependency-free WebAssembly module over `chronograph-core` for browsers and JavaScript
//! runtimes. The module speaks one JSON request/response protocol ([`Session::handle`]): build
//! and edit versioned graphs, branch, diff, merge, rebase and revert them, travel through their
//! history, run graph queries and the algorithm library, keep incremental indexes, and save and
//! load the binary snapshot format.
//!
//! ## ABI
//!
//! Build with `cargo build --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm`.
//! The module exports its `memory` and three functions:
//!
//! * `cg_input(len) -> ptr`: reserves `len` bytes for the next request and returns their
//!   address; the host writes the UTF-8 request there.
//! * `cg_call(len) -> len`: handles the request and returns the length of the UTF-8 response.
//! * `cg_output() -> ptr`: the address of the response, valid until the next call.
//!
//! The host must re-read `memory.buffer` after every call because handling a request can grow
//! the memory. The bundled JavaScript wrapper (`site/playground/chronograph.js` in the
//! repository) does all of this and also decodes the protocol's tagged values (exact integers
//! as `BigInt`). The module is single-threaded and imports nothing. A Rust panic would abort the
//! instance (`unreachable` trap); the API never panics on malformed requests, but a host should
//! treat a trap as fatal and instantiate the module again.

#![doc(
    html_logo_url = "https://yoichiozaki.github.io/chronograph/assets/icon.svg",
    html_favicon_url = "https://yoichiozaki.github.io/chronograph/assets/icon.svg"
)]
#![warn(missing_docs)]

mod analytics;
mod api;
mod args;
mod convert;
mod datalog;
mod exact;
mod json;
mod library;
mod ontology;
mod rdf;
mod shacl;
mod sparql;
mod standing;
mod standing_sparql;
mod stream;

use std::cell::RefCell;

pub use api::Session;

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::new());
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Reserves `len` bytes for the next request and returns their address in linear memory.
// Exported symbols are the module's ABI; they hand out addresses but never dereference
// pointers they receive, so no `unsafe` block is needed.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn cg_input(len: usize) -> *mut u8 {
    INPUT.with_borrow_mut(|buffer| {
        buffer.clear();
        buffer.resize(len, 0);
        buffer.as_mut_ptr()
    })
}

/// Handles the first `len` bytes of the request buffer and returns the response length.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn cg_call(len: usize) -> usize {
    let response = INPUT.with_borrow(|buffer| match buffer.get(..len) {
        None => error_response("the request length exceeds the reserved input buffer"),
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => SESSION.with_borrow_mut(|session| session.handle(text)),
            Err(_) => error_response("the request is not valid UTF-8"),
        },
    });
    OUTPUT.with_borrow_mut(|out| {
        *out = response.into_bytes();
        out.len()
    })
}

/// The address of the last response.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn cg_output() -> *const u8 {
    OUTPUT.with_borrow(|out| out.as_ptr())
}

fn error_response(message: &str) -> String {
    let mut out = String::new();
    json::obj([("error", convert::ApiError::request(message).to_json())]).write(&mut out);
    out
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod abi_tests {
    use super::*;

    fn call(request: &[u8]) -> String {
        let ptr = cg_input(request.len());
        INPUT.with_borrow_mut(|buffer| {
            assert_eq!(buffer.as_mut_ptr(), ptr);
            buffer.copy_from_slice(request);
        });
        let len = cg_call(request.len());
        let out = OUTPUT.with_borrow(|out| {
            assert_eq!(out.as_ptr(), cg_output());
            out.clone()
        });
        assert_eq!(out.len(), len);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn exports_round_trip_requests() {
        let reply = call(br#"{"op":"create","edits":[{"op":"add_node","id":"a"}]}"#);
        assert!(reply.starts_with(r#"{"ok":{"snapshot":"#), "{reply}");
        let bad = call(b"\xff");
        assert!(bad.contains("not valid UTF-8"), "{bad}");
        assert!(cg_call(usize::MAX).gt(&0));
        let reply = OUTPUT.with_borrow(|out| String::from_utf8(out.clone()).unwrap());
        assert!(reply.contains("exceeds"), "{reply}");
    }
}
