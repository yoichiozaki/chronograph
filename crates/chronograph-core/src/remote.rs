//! Replication over HTTP between machines: [`RepositoryServer`] serves a [`Repository`], and a
//! [`RemoteRepository`] (an `http://` URL) is a [`Remote`] that [`Repository::push`],
//! [`Repository::fetch`], [`Repository::pull`] and [`Repository::clone_from`] accept like a
//! local repository.
//!
//! # Protocol
//!
//! HTTP/1.1, with one request after the other on a connection. The server closes one that is idle for
//! 15 seconds or whose place another client needs, and a client uses one again within 10 seconds, or
//! opens another one. The bodies of requests and of the server's answers have a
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
//! clients turn them back into the [`Error`] the server saw (`NotFastForward`, `RefConflict`, `PushRejected`,
//! `CommitNotFound`, `RefNotFound`, `InvalidFormat`, `InvalidArgument`, `Locked`, and `NestedRef`,
//! the `Io` of a ref that cannot be created beside another one: `a/b` beside `a`). With a
//! token, every request needs `Authorization: Bearer <token>` (`401` otherwise). There may be several, one
//! for each user (the client sends no name: the server knows whose token it is), and one more may
//! allow reading only (`403` for `POST /refs/<name>`, `POST /objects` and `PUT /objects/<id>`; see
//! [`ServerOptions`]). The server checks the token, the path and the declared size before it reads a body
//! (uploads of 1 MiB or more wait for `100 Continue`), and accepts at most 64 connections at a time (`503`; clients
//! retry it, and connections that break before the response is complete, up to five attempts), 16 KiB of request headers sent within 30 seconds, bodies of 4 GiB for
//! uploads, 4096 IDs for the lists and 1 KiB otherwise. Both sides give up on a peer that stalls:
//! the server waits 60 seconds for data in all, the client its timeout, and every KiB moved earns
//! one second of the waiting time back, so moving `n` KiB takes at most the waiting time and `n`
//! seconds. The server has no TLS: serve on a trusted network, behind a proxy that terminates TLS, or
//! behind an SSH tunnel. A client reaches such a proxy with [`RemoteRepository::with_connector`] and an
//! `https://` URL (with a path prefix for proxies that route by path).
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

mod client;
mod connect;
mod framing;
mod paced;
mod server;
#[cfg(test)]
mod tests;

#[cfg(doc)]
use crate::{
    Error,
    repo::{Remote, Repository},
};
pub use client::RemoteRepository;
pub use connect::{Connection, Connector, TcpConnector};
pub use server::{Push, RepositoryServer, ServerOptions};
