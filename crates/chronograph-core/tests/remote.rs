//! Replication over HTTP: a `RepositoryServer` on the loopback and `RemoteRepository` clients.

#[path = "common/packs.rs"]
#[allow(dead_code)]
mod packs;

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

use chronograph_core::{
    CommitId, Connection, Connector, Error, GcOptions, Graph, Push, Remote, RemoteRepository,
    Repository, RepositoryServer, ServerOptions, Snapshot, merge, revert,
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fresh temporary directory, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "chronograph-remote-test-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        TempDir(dir)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn base() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 3).unwrap();
    g.commit("v1")
}

/// Serves a new repository holding `main` = [`base`].
fn serve(tmp: &TempDir, token: Option<&str>) -> (RepositoryServer, RemoteRepository, CommitId) {
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let id = origin.publish("main", &base(), None).unwrap().commit_id();
    let server = RepositoryServer::start(origin, "127.0.0.1:0", token.map(str::to_string)).unwrap();
    let mut remote = RemoteRepository::new(&server.url()).unwrap();
    if let Some(t) = token {
        remote = remote.with_token(t).unwrap();
    }
    (server, remote, id)
}

/// Commits `edit` on top of the local `main` and moves the local ref.
fn commit_on_main(repo: &Repository, message: &str, edit: impl FnOnce(&mut Graph)) -> CommitId {
    let current = repo.get_ref("main").unwrap();
    let mut w = repo.checkout("main").unwrap().branch();
    edit(&mut w);
    let s = w.commit(message);
    let id = repo.store(&s).unwrap();
    repo.update_ref("main", Some(id), current).unwrap();
    id
}

#[test]
fn replicates_with_clone_push_fetch_and_pull() {
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, Some("t0ken"));
    let a = Repository::clone_from(&remote, tmp.join("a")).unwrap();
    assert_eq!(a.get_ref("main").unwrap(), Some(v1));
    assert_eq!(a.checkout("main").unwrap().commit_id(), v1);

    let v2 = commit_on_main(&a, "v2", |g| g.add_node("c").unwrap());
    let v3 = commit_on_main(&a, "v3", |g| g.add_edge("b", "c", 1).unwrap());
    assert_eq!(a.push(&remote, "main").unwrap(), v3);

    let b = Repository::init(tmp.join("b")).unwrap();
    assert_eq!(b.fetch(&remote, "main").unwrap(), v3);
    assert_eq!(b.get_ref("main").unwrap(), None, "fetch moves no local ref");
    assert_eq!(b.pull(&remote, "main").unwrap(), v3);
    let s = b.checkout("main").unwrap();
    assert_eq!((s.node_count(), s.edge_count()), (3, 2));
    let log: Vec<String> = b
        .log(v3)
        .unwrap()
        .iter()
        .map(|c| c.message.clone())
        .collect();
    assert_eq!(log, ["v1", "v2", "v3"]);
    assert!(b.is_ancestor(v2, v3).unwrap());
    // Pushing again is a no-op; unknown refs are reported as such.
    assert_eq!(a.push(&remote, "main").unwrap(), v3);
    assert!(matches!(b.fetch(&remote, "nope"), Err(Error::RefNotFound(n)) if n == "nope"));
    server.stop();
}

#[test]
fn divergent_pushes_are_rejected_and_can_be_merged() {
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, None);
    let a = Repository::clone_from(&remote, tmp.join("a")).unwrap();
    let b = Repository::clone_from(&remote, tmp.join("b")).unwrap();
    let va = commit_on_main(&a, "from a", |g| g.add_node("x").unwrap());
    let vb = commit_on_main(&b, "from b", |g| g.add_node("y").unwrap());
    a.push(&remote, "main").unwrap();
    match b.push(&remote, "main") {
        Err(Error::NotFastForward { name, current, new }) => {
            assert_eq!(name, "main");
            assert_eq!(current, va.to_string());
            assert_eq!(new, vb.to_string());
        }
        other => panic!("expected NotFastForward, got {other:?}"),
    }
    // Fetch, merge the local work into the remote tip (the merge's parent), move the local ref
    // to the merge and push again.
    let tip = b.fetch(&remote, "main").unwrap();
    let merged = merge(
        &b.load(tip).unwrap(),
        &b.checkout("main").unwrap(),
        "merge b",
    )
    .unwrap();
    let id = b.publish("main", &merged, Some(vb)).unwrap().commit_id();
    assert_eq!(b.push(&remote, "main").unwrap(), id);
    let check = Repository::clone_from(&remote, tmp.join("check")).unwrap();
    let s = check.checkout("main").unwrap();
    assert!(s.has_node("x") && s.has_node("y"));
    server.stop();
}

#[test]
fn tokens_are_enforced() {
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, Some("right"));
    let local = Repository::init(tmp.join("local")).unwrap();
    for client in [
        RemoteRepository::new(&server.url()).unwrap(),
        RemoteRepository::new(&server.url())
            .unwrap()
            .with_token("wrong")
            .unwrap(),
    ] {
        match local.fetch(&client, "main") {
            Err(Error::Io { message, .. }) => assert!(message.contains("token"), "{message}"),
            other => panic!("expected an authorization failure, got {other:?}"),
        }
    }
    assert_eq!(local.fetch(&remote, "main").unwrap(), v1);
    assert!(matches!(
        RepositoryServer::start(
            Repository::init(tmp.join("x")).unwrap(),
            "127.0.0.1:0",
            Some("has space".into())
        ),
        Err(Error::InvalidArgument(_))
    ));
    server.stop();
}

#[test]
fn read_tokens_read_and_cannot_write() {
    let tmp = TempDir::new();
    let options = ServerOptions::new().with_token("w").with_read_token("r");
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let v1 = origin.publish("main", &base(), None).unwrap().commit_id();
    let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options).unwrap();
    let client = |token: &str| {
        let remote = RemoteRepository::new(&server.url()).unwrap();
        remote.with_token(token).unwrap()
    };
    let (reader, writer) = (client("r"), client("w"));
    // Everything that reads works with either token.
    for (name, remote) in [("by-reader", &reader), ("by-writer", &writer)] {
        let copy = Repository::clone_from(remote, tmp.join(name)).unwrap();
        assert_eq!(copy.fetch(remote, "main").unwrap(), v1);
        assert_eq!(copy.pull(remote, "main").unwrap(), v1);
        assert_eq!(remote.remote_refs().unwrap(), [("main".to_string(), v1)]);
    }
    // A push with the read token changes nothing, whether it sends commits or only moves a ref.
    let local = Repository::open(tmp.join("by-reader")).unwrap();
    let v2 = commit_on_main(&local, "v2", |g| g.add_node("c").unwrap());
    let served = Repository::open(tmp.join("origin")).unwrap();
    let refused = |result: Result<CommitId, Error>| {
        assert!(
            matches!(&result, Err(Error::Io { message, .. }) if message.contains("reading only")),
            "{result:?}"
        );
    };
    refused(local.push(&reader, "main"));
    assert!(!served.contains(v2));
    assert_eq!(local.push(&writer, "main").unwrap(), v2);
    refused(reader.remote_fast_forward("new", v1));
    assert_eq!(served.refs().unwrap(), [("main".to_string(), v2)]);
    // Route by route: 403 before the body is sent, 401 without one of the tokens.
    let addr = server.local_addr();
    let status = |token: Option<&str>, route: &str, more: &str| {
        let authorization =
            token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        raw(
            addr,
            format!("{route} HTTP/1.1\r\n{authorization}{more}\r\n").as_bytes(),
        )
    };
    let upload = "Expect: 100-continue\r\nContent-Length: 1000000\r\n";
    for route in [
        "POST /objects".to_string(),
        format!("PUT /objects/{v1}"),
        "POST /refs/main".to_string(),
    ] {
        let (code, body) = status(Some("r"), &route, upload);
        assert_eq!((code, body.lines().next()), (403, Some("Forbidden")));
        for token in [None, Some("x"), Some("R"), Some("rr")] {
            assert_eq!(status(token, &route, upload).0, 401, "{route}");
        }
    }
    for route in [
        "GET /refs".to_string(),
        "GET /refs/main".to_string(),
        format!("GET /chain/{v1}/5"),
        format!("HEAD /objects/{v1}"),
        format!("GET /objects/{v1}"),
        "POST /chain/5".to_string(),
        "POST /objects/has".to_string(),
        "POST /objects/batch".to_string(),
    ] {
        assert_eq!(status(Some("r"), &route, "").0, 200, "{route}");
        assert_eq!(status(Some("w"), &route, "").0, 200, "{route}");
        assert_eq!(status(Some("x"), &route, "").0, 401, "{route}");
        assert_eq!(status(None, &route, "").0, 401, "{route}");
    }
    let shown = format!("{server:?}");
    assert!(shown.contains("read_token") && shown.contains("<hidden>"));
    server.stop();
    // With the read token alone nobody can write.
    let options = ServerOptions::new().with_read_token("r");
    let server = RepositoryServer::start_with(served, "127.0.0.1:0", options).unwrap();
    let remote = RemoteRepository::new(&server.url()).unwrap();
    assert!(remote.remote_refs().is_err());
    let reader = remote.with_token("r").unwrap();
    assert_eq!(reader.remote_ref("main").unwrap(), Some(v2));
    refused(reader.remote_fast_forward("new", v1));
    server.stop();
    // Tokens that would allow more than they say, or could not travel in a header.
    for (token, read_token) in [("t", "t"), ("t", ""), ("t", "a b"), ("", "r")] {
        let repo = Repository::open(tmp.join("origin")).unwrap();
        let options = ServerOptions::new()
            .with_token(token)
            .with_read_token(read_token);
        assert!(matches!(
            RepositoryServer::start_with(repo, "127.0.0.1:0", options),
            Err(Error::InvalidArgument(_))
        ));
    }
}

/// Each user has a token, by which the check knows who pushes.
#[test]
fn the_check_knows_who_pushes() {
    let tmp = TempDir::new();
    let options = ServerOptions::new()
        .with_token("shared")
        .with_read_token("public")
        .with_user("ann", "wrong")
        .with_user("ann", "anns")
        .with_user("build", "builds")
        .with_check(|push| {
            if push.name.starts_with("releases/") && push.user != Some("build") {
                return Err(format!("not {:?}", push.user));
            }
            Ok(())
        });
    let shown = format!("{options:?}");
    let origin = Repository::init(tmp.join("origin")).unwrap();
    origin.publish("main", &base(), None).unwrap();
    let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options).unwrap();
    for shown in [shown, format!("{server:?}")] {
        assert!(shown.contains("ann") && shown.contains("build"), "{shown}");
        for token in ["shared", "public", "anns", "builds"] {
            assert!(!shown.contains(&format!("\"{token}\"")), "{shown}");
        }
    }
    let client = |token: &str| {
        let remote = RemoteRepository::new(&server.url()).unwrap();
        remote.with_token(token).unwrap()
    };
    let local = Repository::clone_from(&client("public"), tmp.join("local")).unwrap();
    let v1 = local.get_ref("main").unwrap();
    for (name, token) in [("a", "anns"), ("b", "builds"), ("c", "shared")] {
        local.update_ref(name, v1, None).unwrap();
        local.push(&client(token), name).unwrap();
    }
    local.update_ref("releases/1", v1, None).unwrap();
    for (token, user) in [("anns", "not Some(\"ann\")"), ("shared", "not None")] {
        match local.push(&client(token), "releases/1") {
            Err(Error::PushRejected { reason, .. }) => assert_eq!(reason, user),
            other => panic!("{other:?}"),
        }
    }
    local.push(&client("builds"), "releases/1").unwrap();
    // The name is no token, and neither is what was replaced.
    for token in ["ann", "wrong"] {
        assert!(client(token).remote_refs().is_err());
    }
    assert!(
        client("public")
            .remote_fast_forward("d", v1.unwrap())
            .is_err()
    );
    server.stop();

    // With users alone, nobody else can read.
    let start = |options| {
        let origin = Repository::open(tmp.join("origin")).unwrap();
        RepositoryServer::start_with(origin, "127.0.0.1:0", options)
    };
    let server = start(ServerOptions::new().with_user("ann", "anns")).unwrap();
    let remote = RemoteRepository::new(&server.url()).unwrap();
    assert!(remote.remote_refs().is_err());
    assert_eq!(
        remote
            .with_token("anns")
            .unwrap()
            .remote_refs()
            .unwrap()
            .len(),
        5
    );
    server.stop();
    let twice = ServerOptions::new().with_user("ann", "s3cret");
    for options in [
        twice.clone().with_user("build", "s3cret"),
        twice.clone().with_token("s3cret"),
        twice.with_read_token("s3cret"),
        ServerOptions::new().with_user("", "s3cret"),
        ServerOptions::new().with_user("ann", "s3cret two"),
    ] {
        match start(options) {
            Err(Error::InvalidArgument(why)) => assert!(!why.contains("s3cret"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_health_endpoint_needs_no_token_and_tells_nothing() {
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, Some("k"));
    let addr = server.local_addr();
    let ask = |request: &str| raw(addr, format!("{request} HTTP/1.1\r\n\r\n").as_bytes());
    assert_eq!(ask("GET /healthz"), (200, "ok\n".to_string()));
    assert_eq!(ask("HEAD /healthz"), (200, String::new()));
    assert_eq!(ask("POST /healthz").0, 405);
    // Only this very path goes without the token.
    for path in ["/healthz/", "/healthz?x", "/health", "//healthz", "/refs"] {
        assert_eq!(ask(&format!("GET {path}")).0, 401, "{path}");
    }
    // Not ready: the repository cannot be read. The cause is not told.
    let marker = tmp.join("origin").join("CHRONOGRAPH-REPOSITORY");
    let text = std::fs::read(&marker).unwrap();
    std::fs::remove_file(&marker).unwrap();
    assert_eq!(ask("GET /healthz"), (503, "Unavailable\n".to_string()));
    std::fs::write(&marker, text).unwrap();
    assert_eq!(ask("GET /healthz").0, 200);
    assert!(remote.remote_refs().is_ok());
    server.stop();
}

#[test]
fn concurrent_clients_never_lose_updates() {
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, Some("k"));
    std::thread::scope(|scope| {
        for t in 0..4 {
            let remote = remote.clone();
            let dir = tmp.join(&format!("client{t}"));
            scope.spawn(move || {
                let local = Repository::clone_from(&remote, dir).unwrap();
                for i in 0..5 {
                    loop {
                        local.pull(&remote, "main").ok();
                        let tip = local.fetch(&remote, "main").unwrap();
                        let current = local.get_ref("main").unwrap();
                        let mut w = local.load(tip).unwrap().branch();
                        w.add_node(&format!("t{t}-{i}")).unwrap();
                        let id = local.store(&w.commit(&format!("t{t} i{i}"))).unwrap();
                        local.update_ref("main", Some(id), current).unwrap();
                        match local.push(&remote, "main") {
                            Ok(_) => break,
                            // A push that lost the race is told so; never a ref conflict.
                            Err(Error::NotFastForward { .. }) => continue,
                            Err(e) => panic!("push failed: {e}"),
                        }
                    }
                }
            });
        }
    });
    let check = Repository::clone_from(&remote, tmp.join("check")).unwrap();
    let s = check.checkout("main").unwrap();
    assert_eq!(s.node_count(), 2 + 20, "every client's five nodes arrived");
    assert_eq!(s.history().len(), 21);
    server.stop();
}

#[test]
fn racing_pushes_fail_as_not_fast_forward() {
    const RACERS: usize = 8;
    const ROUNDS: usize = 16;
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, None);
    let barrier = std::sync::Barrier::new(RACERS);
    let outcomes: Vec<Vec<Result<CommitId, Error>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..RACERS)
            .map(|t| {
                let (remote, barrier) = (remote.clone(), &barrier);
                let dir = tmp.join(&format!("racer{t}"));
                scope.spawn(move || {
                    let local = Repository::clone_from(&remote, dir).unwrap();
                    let mut outcomes = Vec::new();
                    for round in 0..ROUNDS {
                        // Every racer builds on the tip the previous round left.
                        barrier.wait();
                        let tip = local.fetch(&remote, "main").unwrap();
                        let current = local.get_ref("main").unwrap();
                        let mut w = local.load(tip).unwrap().branch();
                        w.add_node(&format!("r{round}-t{t}")).unwrap();
                        let id = local.store(&w.commit("child")).unwrap();
                        local.update_ref("main", Some(id), current).unwrap();
                        barrier.wait();
                        outcomes.push(local.push(&remote, "main"));
                    }
                    outcomes
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for round in 0..ROUNDS {
        let results: Vec<_> = outcomes.iter().map(|o| &o[round]).collect();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        for r in results.iter().filter(|r| r.is_err()) {
            assert!(matches!(r, Err(Error::NotFastForward { .. })), "{r:?}");
        }
    }
    let check = Repository::clone_from(&remote, tmp.join("check")).unwrap();
    assert_eq!(check.checkout("main").unwrap().node_count(), 2 + ROUNDS);
    server.stop();
}

#[test]
fn a_full_server_answers_busy_and_clients_retry() {
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, None);
    let addr = server.local_addr();
    // Connections hold the 64 slots while the server waits for the rest of their request lines.
    let idle: Vec<TcpStream> = (0..64)
        .map(|_| {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(b"G").unwrap();
            stream
        })
        .collect();
    // A busy server closes the connection without waiting for the request, which may reset it
    // before this client has read the answer: then try again, as the library's client does.
    let busy = (0..100).find_map(|_| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let (status, body) = try_raw(addr, b"GET /refs HTTP/1.1\r\n\r\n").ok()?;
        (status == 503).then_some(body)
    });
    assert_eq!(busy.as_deref().and_then(|b| b.lines().next()), Some("Busy"));
    // A client that arrives now retries until slots free up.
    let client = std::thread::spawn(move || remote.remote_ref("main"));
    std::thread::sleep(std::time::Duration::from_millis(60));
    drop(idle);
    assert_eq!(client.join().unwrap().unwrap(), Some(v1));
    server.stop();
}

/// Sends raw bytes to the server and returns the status and body.
fn raw(addr: SocketAddr, request: &[u8]) -> (u16, String) {
    try_raw(addr, request).unwrap_or_else(|e| {
        let begin = String::from_utf8_lossy(&request[..request.len().min(80)]);
        panic!("{begin:?}: {e}")
    })
}

fn try_raw(addr: SocketAddr, request: &[u8]) -> std::io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(addr)?;
    stream.write_all(request)?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = response
        .split_once("\r\n\r\n")
        .map_or("", |(_, b)| b)
        .to_string();
    Ok((status, body))
}

/// A process that starts during a request, as a child of the server's, does not keep the client waiting. (On
/// Windows it inherits what `accept` returns.)
#[test]
fn a_child_process_does_not_keep_a_connection_open() {
    const CHILD: &str = "CHRONOGRAPH_TEST_CHILD_THAT_WAITS";
    if std::env::var_os(CHILD).is_some() {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let tmp = TempDir::new();
    let (server, _, _) = serve(&tmp, None);
    let mut stream = TcpStream::connect(server.local_addr()).unwrap();
    let head = "POST /objects/has HTTP/1.1\r\nConnection: close\r\nContent-Length: 65\r\n\
                Expect: 100-continue\r\n\r\n";
    stream.write_all(head.as_bytes()).unwrap();
    let mut go_ahead = [0; "HTTP/1.1 100 Continue\r\n\r\n".len()];
    stream.read_exact(&mut go_ahead).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_child_process_does_not_keep_a_connection_open"])
        .env(CHILD, "1")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let body = format!("{}\n", "ab".repeat(32));
    stream.write_all(body.as_bytes()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut answer = String::new();
    let read = stream.read_to_string(&mut answer);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(read.is_ok(), "{read:?} after {answer:?}");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer:?}");
    server.stop();
}

#[test]
fn malformed_and_hostile_requests_are_rejected() {
    let tmp = TempDir::new();
    let (server, _, v1) = serve(&tmp, None);
    let addr = server.local_addr();
    assert_eq!(raw(addr, b"GARBAGE\r\n\r\n").0, 400);
    assert_eq!(raw(addr, b"GET /refs HTTP/2\r\n\r\n").0, 400);
    assert_eq!(raw(addr, b"GET /nowhere HTTP/1.1\r\n\r\n").0, 404);
    assert_eq!(raw(addr, b"DELETE /refs/main HTTP/1.1\r\n\r\n").0, 405);
    assert_eq!(raw(addr, b"GET /refs/../../etc HTTP/1.1\r\n\r\n").0, 400);
    assert_eq!(raw(addr, b"GET /objects/zz HTTP/1.1\r\n\r\n").0, 400);
    let fake = CommitId::from_str(&"ab".repeat(32)).unwrap();
    let too_large = format!("PUT /objects/{fake} HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n");
    assert_eq!(raw(addr, too_large.as_bytes()).0, 413);
    let chunked = format!("PUT /objects/{fake} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n");
    assert_eq!(raw(addr, chunked.as_bytes()).0, 501);
    let huge = format!("GET /refs HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(20_000));
    assert_eq!(raw(addr, huge.as_bytes()).0, 400);

    // An object whose content does not hash to its ID is refused and not stored.
    let put = format!("PUT /objects/{fake} HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello");
    let (status, body) = raw(addr, put.as_bytes());
    assert_eq!((status, body.lines().next()), (400, Some("InvalidFormat")));
    assert_eq!(
        raw(
            addr,
            format!("HEAD /objects/{fake} HTTP/1.1\r\n\r\n").as_bytes()
        )
        .0,
        404
    );

    // A genuine object whose parent is missing is refused too: take one from another server.
    let other_tmp = TempDir::new();
    let other = Repository::init(other_tmp.join("o")).unwrap();
    let mut g = Graph::directed();
    g.add_node("z").unwrap();
    other.publish("main", &g.commit("r"), None).unwrap();
    let child = commit_on_main(&other, "child", |g| g.add_node("w").unwrap());
    let other_server = RepositoryServer::start(other, "127.0.0.1:0", None).unwrap();
    let mut stream = TcpStream::connect(other_server.local_addr()).unwrap();
    stream
        .write_all(format!("GET /objects/{child} HTTP/1.1\r\nConnection: close\r\n\r\n").as_bytes())
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let object = &response[split..];
    let mut put = format!(
        "PUT /objects/{child} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        object.len()
    )
    .into_bytes();
    put.extend_from_slice(object);
    let (status, body) = raw(addr, &put);
    assert_eq!((status, body.lines().next()), (404, Some("CommitNotFound")));

    // A ref cannot point at a commit the server does not store.
    let post = format!("POST /refs/main HTTP/1.1\r\nContent-Length: 64\r\n\r\n{child}");
    assert_eq!(raw(addr, post.as_bytes()).0, 404);
    let (status, body) = raw(addr, b"GET /refs/main HTTP/1.1\r\n\r\n");
    assert_eq!((status, body.trim()), (200, v1.to_string().as_str()));
    other_server.stop();
    server.stop();
}

/// The error kinds and header limits published in docs/format.md ("Replication protocol").
/// `a` and `a/b` cannot both be refs. A server says which one is in the way in the words of a local
/// repository, without its path.
#[test]
fn a_push_names_the_nested_refs_that_are_in_the_way() {
    let above = "ref \"a/b\" cannot be created while ref \"a\" exists";
    let below = "ref \"a\" cannot be created while refs nested below it exist";
    for (there, here, expected) in [("a", "a/b", above), ("a/b", "a", below)] {
        let tmp = TempDir::new();
        let origin = Repository::init(tmp.join("origin")).unwrap();
        origin.publish(there, &base(), None).unwrap();
        let mine = Repository::init(tmp.join("mine")).unwrap();
        mine.publish(here, &base(), None).unwrap();
        let before = origin.refs().unwrap();
        let place = |pushed: Result<CommitId, Error>| match pushed {
            Err(Error::Io { path, message, .. }) => {
                assert_eq!(message, expected);
                path
            }
            other => panic!("{other:?}"),
        };
        assert!(place(mine.push(&origin, here)).contains("origin"));
        let server = RepositoryServer::start(origin, "127.0.0.1:0", None).unwrap();
        let remote = RemoteRepository::new(&server.url()).unwrap();
        assert_eq!(place(mine.push(&remote, here)), server.url());
        assert_eq!(remote.remote_refs().unwrap(), before);
        server.stop();
    }
}

/// A lock that keeps a ref from being created is told by its name in the repository.
#[test]
fn a_push_names_the_lock_that_is_in_the_way() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let refs = origin.path().join("refs");
    let mine = Repository::init(tmp.join("mine")).unwrap();
    mine.publish("a", &base(), None).unwrap();
    let origin = origin.with_lock_timeout(std::time::Duration::ZERO);
    let server = RepositoryServer::start(origin, "127.0.0.1:0", None).unwrap();
    let remote = RemoteRepository::new(&server.url()).unwrap();
    for lock in ["a.lock", "a/b.lock"] {
        let path = refs.join(lock);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "1\n").unwrap();
        let refused = mine.push(&remote, "a").unwrap_err();
        let place = format!("refs/{lock} of {}", server.url());
        assert_eq!(refused, Error::Locked(place.clone()));
        let text = refused.to_string();
        assert!(
            text.starts_with(&format!("{place} is locked by another writer;")),
            "{text}"
        );
        std::fs::remove_file(&path).unwrap();
    }
    mine.push(&remote, "a").unwrap();
    server.stop();
}

#[test]
fn error_kinds_and_header_limits_match_the_protocol_page() {
    let tmp = TempDir::new();
    let (server, _, v1) = serve(&tmp, None);
    let addr = server.local_addr();
    let kind = |request: &str| {
        let (status, body) = raw(addr, request.as_bytes());
        (status, body.lines().next().unwrap_or("").to_string())
    };
    let post = |path: &str, body: &str| {
        format!(
            "POST {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let cases = [
        // Malformed HTTP.
        ("GARBAGE\r\n\r\n".to_string(), 400, "BadRequest"),
        (
            "GET /refs HTTP/1.1\r\nno colon\r\n\r\n".into(),
            400,
            "BadRequest",
        ),
        (
            format!("GET /chain/{v1} HTTP/1.1\r\n\r\n"),
            400,
            "BadRequest",
        ),
        (
            format!("GET /chain/{v1}/0 HTTP/1.1\r\n\r\n"),
            400,
            "BadRequest",
        ),
        (
            "POST /objects/has HTTP/1.1\r\nContent-Length: 70\r\n\r\nshort".into(),
            400,
            "BadRequest",
        ),
        // Repository arguments.
        (
            "GET /refs/../../etc HTTP/1.1\r\n\r\n".into(),
            400,
            "InvalidArgument",
        ),
        (
            "GET /refs/a.lock HTTP/1.1\r\n\r\n".into(),
            400,
            "InvalidArgument",
        ),
        (
            "GET /objects/zz HTTP/1.1\r\n\r\n".into(),
            400,
            "InvalidArgument",
        ),
        (
            "GET /chain/zz/4 HTTP/1.1\r\n\r\n".into(),
            400,
            "InvalidArgument",
        ),
        (post("/refs/main", "not an id"), 400, "InvalidArgument"),
        (post("/objects/has", "zz\n"), 400, "InvalidArgument"),
        // Object formats.
        (post("/objects", "\u{1}\u{2}\u{3}"), 400, "InvalidFormat"),
        (
            format!(
                "PUT /objects/{} HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello",
                "cd".repeat(32)
            ),
            400,
            "InvalidFormat",
        ),
        // Everything else.
        ("GET /nowhere HTTP/1.1\r\n\r\n".into(), 404, "NotFound"),
        (
            format!("GET /objects/{} HTTP/1.1\r\n\r\n", "ab".repeat(32)),
            404,
            "CommitNotFound",
        ),
        ("GET /refs/nope HTTP/1.1\r\n\r\n".into(), 404, "RefNotFound"),
        (post("/refs/main/x", &v1.to_string()), 409, "NestedRef"),
        (
            "DELETE /refs/main HTTP/1.1\r\n\r\n".into(),
            405,
            "MethodNotAllowed",
        ),
        (
            "PUT /objects/x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".into(),
            501,
            "NotImplemented",
        ),
    ];
    for (request, status, first) in cases {
        assert_eq!(kind(&request), (status, first.to_string()), "{request:?}");
    }
    // Lines: 8,192 bytes counting the CR; the request line apart from the header total.
    let path_of = |len: usize| format!("/{}", "a".repeat(len - "GET / HTTP/1.1\r".len()));
    assert_eq!(
        kind(&format!("GET {} HTTP/1.1\r\n\r\n", path_of(8192))).0,
        404
    );
    assert_eq!(
        kind(&format!("GET {} HTTP/1.1\r\n\r\n", path_of(8193))).0,
        400
    );
    let header = |len: usize| format!("X: {}\r\n", "a".repeat(len - "X: \r".len()));
    let get = |headers: &str| kind(&format!("GET /refs HTTP/1.1\r\n{headers}\r\n")).0;
    assert_eq!(get(&header(8192)), 200);
    assert_eq!(get(&header(8193)), 400);
    // Headers: 16,384 bytes in all, each line with its CRLF, the final empty line included.
    let pair = |a: usize, b: usize| format!("{}{}", header(a + 1), header(b + 1));
    assert_eq!(get(&pair(8189, 8189)), 200, "8191 + 8191 + 2 bytes");
    assert_eq!(get(&pair(8189, 8190)), 400, "16,385 bytes");
    let long_line = format!("GET {} HTTP/1.1\r\n{}\r\n", path_of(8192), pair(8189, 8189));
    assert_eq!(kind(&long_line).0, 404);
    server.stop();
}

#[test]
#[ignore = "measurement: cargo test --release --test remote -- --ignored --nocapture"]
fn replication_throughput() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let mut g = Graph::directed();
    g.add_node("n0").unwrap();
    let mut snap = g.commit("c0");
    for i in 1..1000 {
        let mut w = snap.branch();
        w.add_node(&format!("n{i}")).unwrap();
        w.add_edge(&format!("n{}", i - 1), &format!("n{i}"), i)
            .unwrap();
        snap = w.commit(&format!("c{i}"));
    }
    origin.publish("main", &snap, None).unwrap();
    let target = Repository::init(tmp.join("target")).unwrap();
    let server = RepositoryServer::start(target, "127.0.0.1:0", Some("k".into())).unwrap();
    let remote = RemoteRepository::new(&server.url())
        .unwrap()
        .with_token("k")
        .unwrap();
    let start = std::time::Instant::now();
    origin.push(&remote, "main").unwrap();
    let push = start.elapsed();
    let start = std::time::Instant::now();
    let copy = Repository::clone_from(&remote, tmp.join("copy")).unwrap();
    let clone = start.elapsed();
    assert_eq!(copy.checkout("main").unwrap().node_count(), 1000);
    println!("1000 commits over loopback: push {push:?}, clone {clone:?}");
    let start = std::time::Instant::now();
    let local = Repository::init(tmp.join("local")).unwrap();
    origin.push(&local, "main").unwrap();
    println!(
        "1000 commits between directories: push {:?}",
        start.elapsed()
    );
    let next = commit_on_main(&origin, "one more", |g| g.add_node("extra").unwrap());
    let start = std::time::Instant::now();
    assert_eq!(origin.push(&remote, "main").unwrap(), next);
    println!("1 new commit on top of 1000: push {:?}", start.elapsed());
    let start = std::time::Instant::now();
    assert_eq!(copy.pull(&remote, "main").unwrap(), next);
    println!("1 new commit on top of 1000: pull {:?}", start.elapsed());
    let start = std::time::Instant::now();
    origin.push(&remote, "main").unwrap();
    println!("nothing new: push {:?}", start.elapsed());
    server.stop();
}

/// Starts pushing a new commit of a clone to `remote`'s `main` while another writer holds the
/// ref lock of the served repository at `origin`, and returns once the server is executing the
/// ref update: the pushing thread, the commit, and the lock file.
fn push_into_held_lock(
    tmp: &TempDir,
    remote: RemoteRepository,
    origin: &Repository,
    clone: &str,
) -> (
    std::thread::JoinHandle<chronograph_core::Result<CommitId>>,
    CommitId,
    PathBuf,
) {
    let local = Repository::clone_from(&remote, tmp.join(clone)).unwrap();
    let new = commit_on_main(&local, clone, |g| g.add_node(clone).unwrap());
    let lock = origin.path().join("refs").join("main.lock");
    std::fs::write(&lock, "another writer").unwrap();
    let pusher = std::thread::spawn(move || local.push(&remote, "main"));
    // The objects arrive first; the ref update follows at once and waits for the lock.
    while !origin.contains(new) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::thread::sleep(std::time::Duration::from_millis(1_500));
    (pusher, new, lock)
}

#[test]
fn draining_completes_requests_in_progress_and_closes_idle_connections() {
    use std::time::{Duration, Instant};
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, None);
    let origin = Repository::open(tmp.join("origin")).unwrap();
    // A connection that never sends its request is closed, not waited for (it could hold the
    // server for 30 seconds).
    let mut idle = TcpStream::connect(server.local_addr()).unwrap();
    let (pusher, new, lock) = push_into_held_lock(&tmp, remote, &origin, "late");
    let released = lock.clone();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_file(released).unwrap();
    });
    let started = Instant::now();
    assert!(server.drain(Duration::from_secs(20)));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "idle connection waited for"
    );
    // The ref update completed and released its lock before drain returned.
    assert_eq!(origin.get_ref("main").unwrap(), Some(new));
    assert!(!lock.exists());
    assert_eq!(pusher.join().unwrap().unwrap(), new);
    release.join().unwrap();
    let mut rest = Vec::new();
    let _ = idle.read_to_end(&mut rest);
    assert!(
        rest.is_empty() || rest.starts_with(b"HTTP/1.1 400"),
        "{rest:?}"
    );
    assert_ne!(new, v1);

    // A request that outlasts the timeout is reported, and the server stays stopped.
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, None);
    let url = server.url();
    let origin = Repository::open(tmp.join("origin")).unwrap();
    let (pusher, new, lock) = push_into_held_lock(&tmp, remote, &origin, "stuck");
    assert!(!server.drain(Duration::from_millis(200)));
    assert!(TcpStream::connect(url.trim_start_matches("http://")).is_err());
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(pusher.join().unwrap().unwrap(), new);
}

#[test]
fn a_stopped_server_refuses_connections() {
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, None);
    let url = server.url();
    server.stop();
    let local = Repository::init(tmp.join("local")).unwrap();
    let remote = remote.with_timeout(std::time::Duration::from_secs(2));
    assert!(matches!(local.fetch(&remote, "main"), Err(Error::Io { path, .. }) if path == url));
}

/// Reads one CRLF-terminated line from a raw connection.
fn line(stream: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read(&mut byte).unwrap() == 1 {
        out.push(byte[0]);
        if out.ends_with(b"\r\n") {
            break;
        }
    }
    String::from_utf8(out).unwrap()
}

/// A scripted server for `connections` connections; the handle returns what `script` returns.
fn mock<F>(connections: usize, script: F) -> (String, std::thread::JoinHandle<Vec<String>>)
where
    F: Fn(usize, &mut TcpStream) -> String + Send + 'static,
{
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        (0..connections)
            .map(|i| script(i, &mut listener.accept().unwrap().0))
            .collect()
    });
    (url, handle)
}

/// Reads a request's line and headers from a raw connection.
fn head_of(stream: &mut TcpStream) -> String {
    let mut head = String::new();
    loop {
        let l = line(stream);
        head.push_str(&l);
        if l == "\r\n" || l.is_empty() {
            return head;
        }
    }
}

fn reply(stream: &mut TcpStream, status: &str, body: &str) {
    let text = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(text.as_bytes()).unwrap();
}

/// Reads the body announced by `head`'s `Content-Length`.
fn drain_body(stream: &mut TcpStream, head: &str) -> Vec<u8> {
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .map_or(0, |n| n.trim().parse().unwrap());
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).unwrap();
    body
}

#[test]
fn batch_requests_are_bounded_and_checked() {
    let tmp = TempDir::new();
    let (server, _, v1) = serve(&tmp, None);
    let addr = server.local_addr();
    let get = |path: String| raw(addr, format!("GET {path} HTTP/1.1\r\n\r\n").as_bytes());
    let (status, body) = get(format!("/chain/{v1}/16"));
    assert_eq!((status, body.as_str()), (200, format!("{v1}\n").as_str()));
    for bad in ["0", "4097", "x", ""] {
        assert_eq!(get(format!("/chain/{v1}/{bad}")).0, 400, "{bad:?}");
    }
    assert_eq!(get(format!("/chain/{v1}")).0, 400);
    let unknown = "12".repeat(32);
    assert_eq!(get(format!("/chain/{unknown}/4")).0, 404);

    let post = |path: &str, body: &[u8]| {
        let mut request = format!(
            "POST {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        raw(addr, &request)
    };
    let (status, body) = post("/objects/has", format!("{v1}\n{unknown}\n").as_bytes());
    assert_eq!((status, body.as_str()), (200, "10\n"));
    let too_many = format!("{v1}\n").repeat(4097);
    assert_eq!(post("/objects/has", too_many.as_bytes()).0, 413);
    let (status, body) = post("/objects/batch", b"not-an-id\n");
    assert_eq!(
        (status, body.lines().next()),
        (400, Some("InvalidArgument"))
    );
    let (status, body) = post("/objects/batch", format!("{unknown}\n").as_bytes());
    assert_eq!((status, body.lines().next()), (404, Some("CommitNotFound")));
    let (status, body) = post("/objects", &[1, 2, 3]);
    assert_eq!((status, body.lines().next()), (400, Some("InvalidFormat")));
    assert_eq!(raw(addr, b"GET /objects/batch HTTP/1.1\r\n\r\n").0, 405);
    server.stop();
}

/// The age of a commit protects it between its upload and the move of a ref to it.
#[test]
fn an_upload_of_a_commit_that_is_there_renews_its_age() {
    let tmp = TempDir::new();
    let (server, _, id) = serve(&tmp, None);
    let origin = Repository::open(tmp.join("origin")).unwrap();
    origin.update_ref("main", None, Some(id)).unwrap();
    let hex = id.to_string();
    let object = packs::object(origin.path(), id).unwrap();
    let mut frame: Vec<u8> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    frame.extend((object.len() as u64).to_le_bytes());
    frame.extend(&object);
    let hour = GcOptions::new()
        .with_min_age(Duration::from_secs(3600))
        .with_dry_run(true);
    let one = format!("PUT /objects/{id}");
    for (what, body) in [(one.as_str(), &object), ("POST /objects", &frame)] {
        let old = SystemTime::now() - Duration::from_secs(7200);
        packs::set_time(origin.path(), id, old);
        assert_eq!(origin.gc(&hour).unwrap().recent, 0, "{what}");
        let head = format!("{what} HTTP/1.1\r\nContent-Length: {}\r\n\r\n", body.len());
        let (status, answer) = raw(server.local_addr(), &[head.as_bytes(), body].concat());
        assert!(matches!(status, 200 | 201), "{what}: {status} {answer}");
        assert_eq!(origin.gc(&hour).unwrap().recent, 1, "{what}");
    }
    server.stop();
}

#[test]
fn listings_that_lead_in_circles_are_detected() {
    let tmp = TempDir::new();
    let local = Repository::init(tmp.join("local")).unwrap();
    let id = |k: usize| format!("{k:064x}");
    let page = |ids: Vec<usize>, next: usize| {
        let lines: String = ids.into_iter().map(|k| id(k) + "\n").collect();
        format!("{lines}next {}\n", id(next))
    };
    let from_to = |a: usize, b: usize| (a..b).collect::<Vec<_>>();
    // The answers to one chain request after the other, and what is wrong with the last one.
    let cases = [
        (vec![page(vec![0], 0)], "ends early"),
        (vec![page(from_to(0, 16), 0)], "comes twice"),
        (vec![page([0, 1].repeat(8), 0)], "comes twice"),
        (vec![page([0, 1].repeat(8), 2)], "comes twice"),
        (
            vec![page(from_to(0, 16), 16), page(from_to(16, 48), 3)],
            "comes twice",
        ),
        (
            vec![page(from_to(0, 16), 16), page(from_to(16, 47), 47)],
            "ends early",
        ),
    ];
    for (answers, wrong) in cases {
        let tip = id(0);
        // Another request would find the connection refused, which is another error.
        let (url, done) = mock(1 + answers.len(), move |i, s| {
            let head = head_of(s);
            match i {
                0 => reply(s, "200 OK", &format!("{tip}\n")),
                _ => reply(s, "200 OK", &answers[i - 1]),
            }
            head
        });
        let result = local.fetch(&RemoteRepository::new(&url).unwrap(), "main");
        assert!(
            matches!(&result, Err(Error::InvalidFormat(m)) if m.contains(wrong)),
            "{wrong}: {result:?}"
        );
        done.join().unwrap();
    }
}

#[test]
fn the_server_reports_a_history_that_leads_in_circles() {
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, None);
    // Two objects whose headers name each other as the parent.
    let ids = ["b".repeat(64), "c".repeat(64)];
    for (id, parent) in [(&ids[0], 0xcc), (&ids[1], 0xbb)] {
        let dir = tmp.join("origin").join("objects").join(&id[..2]);
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = b"CHRCOMIT\x01\x00\x01".to_vec();
        bytes.extend([parent; 32]);
        std::fs::write(dir.join(&id[2..]), bytes).unwrap();
    }
    let addr = server.local_addr();
    for limit in [2, 16, 4096] {
        let request = format!("GET /chain/{}/{limit} HTTP/1.1\r\n\r\n", ids[0]);
        let (status, body) = raw(addr, request.as_bytes());
        assert_eq!((status, body.lines().next()), (400, Some("InvalidFormat")));
        assert!(body.contains("leads back"), "{body}");
    }
    // A ref that points there cannot be fetched, and `main` cannot be moved there.
    std::fs::write(
        tmp.join("origin").join("refs").join("bad"),
        format!("{}\n", ids[0]),
    )
    .unwrap();
    let local = Repository::init(tmp.join("local")).unwrap();
    for result in [
        local.fetch(&remote, "bad"),
        remote.remote_fast_forward("main", CommitId::from_str(&ids[0]).unwrap()),
    ] {
        assert!(
            matches!(&result, Err(Error::InvalidFormat(m)) if m.contains("leads back")),
            "{result:?}"
        );
    }
    assert_eq!(remote.remote_ref("main").unwrap(), Some(v1));
    server.stop();
}
#[test]
fn a_dishonest_history_listing_is_detected() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let root = origin.publish("main", &base(), None).unwrap().commit_id();
    let local = Repository::clone_from(&origin, tmp.join("local")).unwrap();
    commit_on_main(&origin, "middle", |g| g.add_node("m").unwrap());
    let tip = commit_on_main(&origin, "tip", |g| g.add_node("t").unwrap());
    let tip_bytes = origin.remote_read(&[tip]).unwrap().remove(0);
    // The server claims that `tip`'s parent is `root`, which the client already has.
    let (url, done) = mock(3, move |i, s| {
        let head = head_of(s);
        drain_body(s, &head);
        match i {
            0 => reply(s, "200 OK", &format!("{tip}\n")),
            1 => reply(s, "200 OK", &format!("{tip}\n{root}\n")),
            _ => {
                let mut frame = (tip_bytes.len() as u64).to_le_bytes().to_vec();
                frame.extend_from_slice(&tip_bytes);
                let mut text = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    frame.len()
                )
                .into_bytes();
                text.extend_from_slice(&frame);
                s.write_all(&text).unwrap();
            }
        }
        head.lines().next().unwrap().to_string()
    });
    let remote = RemoteRepository::new(&url).unwrap();
    match local.fetch(&remote, "main") {
        Err(Error::InvalidFormat(m)) => assert!(m.contains("does not continue"), "{m}"),
        other => panic!("expected the lie to be caught, got {other:?}"),
    }
    let requests = done.join().unwrap();
    assert!(requests[1].starts_with("GET /chain/"), "{requests:?}");
    assert!(!local.contains(tip), "nothing was stored");
}

#[test]
fn a_push_whose_reply_was_lost_can_already_be_in_the_history() {
    let id = CommitId::from_str(&"ab".repeat(32)).unwrap();
    let tip = CommitId::from_str(&"cd".repeat(32)).unwrap();
    let parent = CommitId::from_str(&"ef".repeat(32)).unwrap();
    for merged in [true, false] {
        let (url, done) = mock(3, move |i, s| {
            let head = head_of(s);
            if i < 2 {
                assert_eq!(drain_body(s, &head), id.to_string().as_bytes());
                if i == 1 {
                    reply(
                        s,
                        "409 Conflict",
                        &format!("NotFastForward\nmain\n{tip}\n{id}"),
                    );
                }
            } else {
                assert!(head.starts_with(&format!("GET /chain/{tip}/")));
                let page = if merged {
                    format!("{tip} {parent} {id}\n{parent}\n{id}\n")
                } else {
                    format!("{tip} {parent}\n{parent}\n")
                };
                reply(s, "200 OK", &page);
            }
            head
        });
        let remote = RemoteRepository::new(&url).unwrap();
        let result = remote.remote_fast_forward("main", id);
        if merged {
            assert_eq!(result.unwrap(), id);
        } else {
            assert!(matches!(result, Err(Error::NotFastForward { .. })));
        }
        done.join().unwrap();
    }
}

#[test]
fn a_push_must_acknowledge_the_id_sent() {
    let id = CommitId::from_str(&"ab".repeat(32)).unwrap();
    let (url, done) = mock(1, |_, s| {
        let head = head_of(s);
        drain_body(s, &head);
        reply(s, "200 OK", &"cd".repeat(32));
        head
    });
    let remote = RemoteRepository::new(&url).unwrap();
    assert!(matches!(
        remote.remote_fast_forward("main", id),
        Err(Error::Io { .. })
    ));
    done.join().unwrap();
}

#[test]
fn only_response_headers_may_lack_a_colon() {
    let headers = "ignored\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n";
    let remote = answer(1, format!("HTTP/1.1 200 OK\r\n{headers}"));
    assert!(remote.remote_refs().unwrap().is_empty());
    let tmp = TempDir::new();
    let (server, _, _) = serve(&tmp, None);
    assert_eq!(
        raw(
            server.local_addr(),
            format!("GET /refs HTTP/1.1\r\n{headers}").as_bytes()
        )
        .0,
        400
    );
}

#[test]
fn clients_retry_connections_that_break() {
    let id = CommitId::from_str(&"9a".repeat(32)).unwrap();
    // The first two connections close without an answer; the third answers.
    let (url, done) = mock(3, move |i, s| {
        let head = head_of(s);
        if i == 2 {
            reply(s, "200 OK", &format!("{id}\n"));
        }
        head.lines().next().unwrap().to_string()
    });
    let remote = RemoteRepository::new(&url).unwrap();
    assert_eq!(remote.remote_ref("main").unwrap(), Some(id));
    assert_eq!(done.join().unwrap().len(), 3);
    // A server that never answers is given up on after five attempts.
    let (url, done) = mock(5, |_, s| head_of(s));
    let err = RemoteRepository::new(&url)
        .unwrap()
        .remote_ref("main")
        .unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err:?}");
    assert_eq!(done.join().unwrap().len(), 5);
    // Connections that break inside the status line or a header line are retried as well.
    let full = format!("HTTP/1.1 200 OK\r\nContent-Length: 65\r\nConnection: close\r\n\r\n{id}\n");
    for cut in [8, 13, 17, 23, 40] {
        let text = full.clone();
        let (url, done) = mock(2, move |i, s| {
            head_of(s);
            let bytes = if i == 0 { &text[..cut] } else { &text[..] };
            s.write_all(bytes.as_bytes()).unwrap();
            String::new()
        });
        let remote = RemoteRepository::new(&url).unwrap();
        assert_eq!(remote.remote_ref("main").unwrap(), Some(id), "cut at {cut}");
        assert_eq!(done.join().unwrap().len(), 2);
    }
    // A complete line longer than the limit is not retried.
    let (url, done) = mock(1, |_, s| {
        head_of(s);
        let long = format!("HTTP/1.1 200 OK\r\nX-Long: {}\r\n\r\n", "a".repeat(10_000));
        s.write_all(long.as_bytes()).unwrap();
        String::new()
    });
    let err = RemoteRepository::new(&url)
        .unwrap()
        .remote_ref("main")
        .unwrap_err();
    assert!(
        matches!(&err, Error::Io { message, .. } if message.contains("line too long")),
        "{err:?}"
    );
    assert_eq!(done.join().unwrap().len(), 1);
}

/// Answers `connections` requests with `bytes` each and closes the connections.
fn answer(connections: usize, bytes: String) -> RemoteRepository {
    let (url, _) = mock(connections, move |_, s| {
        let head = head_of(s);
        let _ = s.write_all(bytes.as_bytes());
        head
    });
    RemoteRepository::new(&url).unwrap()
}

#[test]
fn responses_are_framed_strictly() {
    let id = CommitId::from_str(&"ab".repeat(32)).unwrap();
    let refs = format!("main {id}\n");
    let n = refs.len();
    let (a, b) = refs.split_at(11);
    let (la, lb) = (a.len(), b.len());
    let ok = |headers: &str, body: &str| format!("HTTP/1.1 200 OK\r\n{headers}\r\n{body}");
    let chunked = |body: &str| ok("Transfer-Encoding: chunked\r\n", body);
    let plain = ok(&format!("Content-Length: {n}\r\n"), &refs);
    let hint = "HTTP/1.1 103 Early Hints\r\nLink: </x>\r\n\r\n";
    let headers = |second: usize| {
        let (first, second) = ("x".repeat(8186), "x".repeat(second));
        format!("X: {first}\r\nY: {second}\r\n\r\n")
    };
    for text in [
        plain.clone(),
        ok(
            &format!("Content-Length: {n}\r\ncontent-length:{n}\r\n"),
            &refs,
        ),
        // Until the connection closes, as HTTP/1.0 servers do.
        format!("HTTP/1.0 200 OK\r\n\r\n{refs}"),
        // Chunks, as proxies send them, with extensions and trailers.
        chunked(&format!("{n:x}\r\n{refs}\r\n0\r\n\r\n")),
        chunked(&format!(
            "{la:X};a=\"b\"\r\n{a}\r\n00{lb:x}\r\n{b}\r\n000\r\nX: y\r\n\r\n"
        )),
        format!("{}{plain}", hint.repeat(4)),
        // 16,384 bytes of trailers or of an interim answer, each line with its CRLF.
        chunked(&format!("{n:x}\r\n{refs}\r\n0\r\n{}", headers(8186))),
        format!("HTTP/1.1 103 Early Hints\r\n{}{plain}", headers(8186)),
    ] {
        let found = answer(1, text.clone()).remote_refs();
        assert_eq!(found.unwrap(), [("main".to_string(), id)], "{text}");
    }
    let huge = format!("Content-Length: {}\r\n", 1u64 << 32);
    for (text, why) in [
        (
            ok(
                &format!("Content-Length: 999\r\nContent-Length: {n}\r\n"),
                &refs,
            ),
            "conflicting Content-Length",
        ),
        (ok("Content-Length: 70, 70\r\n", &refs), "Content-Length"),
        (
            ok(
                &format!("Transfer-Encoding: chunked\r\nContent-Length: {n}\r\n"),
                &refs,
            ),
            "both Content-Length and Transfer-Encoding",
        ),
        (
            ok("Transfer-Encoding: gzip, chunked\r\n", &refs),
            "unsupported transfer encoding",
        ),
        (
            chunked("0\r\n\r\n").replace("HTTP/1.1", "HTTP/1.0"),
            "unsupported transfer encoding",
        ),
        (chunked("\r\n"), "malformed chunked body"),
        (chunked("zz\r\n"), "malformed chunked body"),
        (
            chunked("+5\r\nhello\r\n0\r\n\r\n"),
            "malformed chunked body",
        ),
        (
            chunked("5\r\nhello world\r\n0\r\n\r\n"),
            // The line after the data should be empty.
            "line too long",
        ),
        (
            chunked(&format!("1;{}\r\na\r\n", "x".repeat(8000)).repeat(4)),
            "malformed chunked body",
        ),
        (
            chunked(&format!("{n:x}\r\n{refs}\r\n0\r\n{}", headers(8187))),
            "headers too large",
        ),
        (
            format!("HTTP/1.1 103 Early Hints\r\n{}{plain}", headers(8187)),
            "headers too large",
        ),
        (chunked("ffffffffffffffff\r\n"), "body too large"),
        (ok(&huge, ""), "body too large"),
        (
            format!("{}{plain}", hint.repeat(5)),
            "too many interim responses",
        ),
        ("HTTP/1.1 2000 OK\r\n\r\n".into(), "status code"),
        (
            "HTTP/1.1 101 Switching Protocols\r\n\r\n".into(),
            "status code",
        ),
    ] {
        // One connection: none of this is worth another attempt.
        let failed = answer(1, text.clone()).remote_refs();
        assert!(
            matches!(&failed, Err(Error::Io { message, .. }) if message.contains(why)),
            "{why}: {failed:?}"
        );
    }
    // A body that breaks off is a broken connection, which is tried again.
    for cut in [n / 2, n + 1] {
        let whole = chunked(&format!("{n:x}\r\n{refs}\r\n0\r\n\r\n"));
        let head = whole.len() - n - 2 - 5;
        let (url, done) = mock(2, move |i, s| {
            head_of(s);
            let end = if i == 0 { head + cut } else { whole.len() };
            s.write_all(&whole.as_bytes()[..end]).unwrap();
            String::new()
        });
        let remote = RemoteRepository::new(&url).unwrap();
        assert_eq!(remote.remote_refs().unwrap().len(), 1);
        assert_eq!(done.join().unwrap().len(), 2);
    }
}

#[test]
fn bodies_without_a_length_are_bounded() {
    let limit = 1 << 20;
    for (length, why) in [
        (limit, "unexpected response"),
        (limit + 1, "body too large"),
    ] {
        let page = "a".repeat(length);
        let failed = answer(1, format!("HTTP/1.1 200 OK\r\n\r\n{page}")).remote_ref("main");
        assert!(
            matches!(&failed, Err(Error::Io { message, .. }) if message.contains(why)),
            "{length}"
        );
    }
    // Of an error only the beginning counts, however long it is.
    let page = format!("NotFastForward\nmain\na\nb\n{}", "x".repeat(limit));
    let failed = answer(1, format!("HTTP/1.1 409 Conflict\r\n\r\n{page}")).remote_refs();
    assert!(matches!(failed, Err(Error::NotFastForward { .. })));
}

#[test]
fn servers_that_stall_are_given_up() {
    use std::time::{Duration, Instant};
    // What the server sends at once, and then again and again. Four interim responses are read,
    // so the next one ends the request however slowly more would follow.
    let interim = "HTTP/1.1 100 Continue\r\n\r\n";
    let interims = interim.repeat(4);
    for (start, drip, why) in [
        ("", "", "timed out"),
        (&interims, interim, "too many interim responses"),
        ("HTTP/1.1 ", "2", "timed out"),
        ("HTTP/1.1 200 OK\r\nX: ", "a", "timed out"),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n",
            "a",
            "timed out",
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            "1\r\na\r\n",
            "timed out",
        ),
        ("HTTP/1.1 500 Oops\r\n\r\n", "a", "timed out"),
    ] {
        let first = start.to_string();
        let (url, done) = mock(1, move |_, s| {
            head_of(s);
            s.write_all(first.as_bytes()).unwrap();
            let begun = Instant::now();
            while begun.elapsed() < Duration::from_secs(30) {
                if s.write_all(drip.as_bytes()).is_err() || (drip.is_empty() && closed(s)) {
                    return "given up".into();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            String::new()
        });
        // A server that does not stall gets time, because it may not have the processor.
        let patience = if why == "timed out" { 300 } else { 8_000 };
        let remote = RemoteRepository::new(&url)
            .unwrap()
            .with_timeout(Duration::from_millis(patience));
        let begun = Instant::now();
        let failed = remote.remote_refs();
        assert!(
            matches!(&failed, Err(Error::Io { message, .. }) if message.contains(why)),
            "{start:?} {drip:?}: {failed:?}"
        );
        assert!(begun.elapsed() < Duration::from_secs(10), "{start:?}");
        assert_eq!(done.join().unwrap(), ["given up"]);
    }
    // A server that does not take the body of a request.
    let (url, done) = mock(1, |_, s| {
        head_of(s);
        std::thread::sleep(Duration::from_secs(2));
        String::new()
    });
    let remote = RemoteRepository::new(&url)
        .unwrap()
        .with_timeout(Duration::from_millis(300));
    let id = CommitId::from_str(&"ab".repeat(32)).unwrap();
    let failed = remote.remote_write(&[(id, vec![0; 32 << 20])]);
    assert!(
        matches!(&failed, Err(Error::Io { message, .. }) if message.contains("timed out")),
        "{failed:?}"
    );
    done.join().unwrap();
    // A server that is only slow may take longer than the timeout: three seconds here.
    let (url, done) = mock(1, |_, s| {
        head_of(s);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 120000\r\n\r\n")
            .unwrap();
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(50));
            s.write_all(&[b'\n'; 2000]).unwrap();
        }
        String::new()
    });
    let remote = RemoteRepository::new(&url)
        .unwrap()
        .with_timeout(Duration::from_secs(2));
    assert_eq!(remote.remote_refs().unwrap(), []);
    done.join().unwrap();
}

/// Whether the other side closed the connection.
fn closed(stream: &mut TcpStream) -> bool {
    stream.set_nonblocking(true).unwrap();
    let read = stream.read(&mut [0; 1]);
    stream.set_nonblocking(false).unwrap();
    !matches!(read, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

#[test]
fn unexpected_successful_replies_are_transport_errors() {
    let id = CommitId::from_str(&"ab".repeat(32)).unwrap();
    // A web server that greets every request with a page instead of the protocol.
    let calls = 6;
    let (url, done) = mock(calls, |_, s| {
        let head = head_of(s);
        drain_body(s, &head);
        reply(s, "200 OK", "<html>Welcome!</html>\n");
        String::new()
    });
    let remote = RemoteRepository::new(&url).unwrap();
    let failures: Vec<(&str, Error)> = vec![
        ("refs", remote.remote_refs().unwrap_err()),
        ("ref", remote.remote_ref("main").unwrap_err()),
        ("chain", remote.remote_chain(id, 4).unwrap_err()),
        ("has", remote.remote_has(&[id]).unwrap_err()),
        ("read", remote.remote_read(&[id]).unwrap_err()),
        (
            "fast-forward",
            remote.remote_fast_forward("main", id).unwrap_err(),
        ),
    ];
    for (what, err) in failures {
        assert!(
            matches!(&err, Error::Io { path, message, .. } if *path == url && message.starts_with("unexpected response")),
            "{what}: {err:?}"
        );
    }
    assert_eq!(done.join().unwrap().len(), calls);
    // Errors the server reports keep their kinds, and invalid local arguments are rejected
    // before any request.
    let (url, done) = mock(1, |_, s| {
        head_of(s);
        reply(
            s,
            "404 Not Found",
            &format!("CommitNotFound\n{}", "cd".repeat(32)),
        );
        String::new()
    });
    let remote = RemoteRepository::new(&url).unwrap();
    assert!(matches!(
        remote.remote_chain(id, 4),
        Err(Error::CommitNotFound(_))
    ));
    done.join().unwrap();
    assert!(matches!(
        remote.remote_ref("bad name"),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn clients_handle_early_answers_silent_servers_and_busy_servers() {
    let id = CommitId::from_str(&"ef".repeat(32)).unwrap();
    let big = vec![(id, vec![7u8; 2 << 20])];

    // A final answer to `Expect: 100-continue`: the body is never sent.
    let (url, done) = mock(1, |_, s| {
        let head = head_of(s);
        reply(s, "413 Content Too Large", "TooLarge\ntoo big\n");
        s.shutdown(std::net::Shutdown::Write).unwrap();
        let mut rest = Vec::new();
        s.read_to_end(&mut rest).unwrap();
        format!("{head}{}", rest.len())
    });
    let err = RemoteRepository::new(&url)
        .unwrap()
        .remote_write(&big)
        .unwrap_err();
    assert!(
        matches!(&err, Error::Io { message, .. } if message == "HTTP 413: TooLarge: too big"),
        "{err:?}"
    );
    let seen = done.join().unwrap().remove(0);
    assert!(seen.contains("Expect: 100-continue\r\n"), "{seen}");
    assert!(
        seen.ends_with("\r\n\r\n0"),
        "no body bytes were sent: {seen}"
    );

    // A server that ignores `Expect` gets the body after a short wait.
    let (url, done) = mock(1, |_, s| {
        let head = head_of(s);
        let body = drain_body(s, &head);
        reply(s, "201 Created", "");
        format!("{head}{}", body[40..].iter().all(|&b| b == 7))
    });
    RemoteRepository::new(&url)
        .unwrap()
        .remote_write(&big)
        .unwrap();
    assert!(done.join().unwrap()[0].ends_with("true"));

    // `503 Busy` is retried; other errors are not.
    let (url, done) = mock(3, move |i, s| {
        head_of(s);
        if i < 2 {
            reply(s, "503 Service Unavailable", "Busy\ntoo many connections");
        } else {
            reply(s, "200 OK", &format!("{id}\n"));
        }
        String::new()
    });
    let remote = RemoteRepository::new(&url).unwrap();
    assert_eq!(remote.remote_ref("main").unwrap(), Some(id));
    done.join().unwrap();
    let (url, done) = mock(1, |_, s| {
        head_of(s);
        reply(
            s,
            "503 Service Unavailable",
            "Locked\nthe ref is locked by another writer",
        );
        String::new()
    });
    let remote = RemoteRepository::new(&url).unwrap();
    // An earlier server does not tell which lock it is.
    let place = format!("the ref of {}", remote.url());
    assert_eq!(remote.remote_ref("main"), Err(Error::Locked(place)));
    done.join().unwrap();
}

#[test]
fn bodies_are_checked_before_they_are_read() {
    let tmp = TempDir::new();
    let (server, _, _) = serve(&tmp, Some("k"));
    let addr = server.local_addr();
    let id = "cd".repeat(32);
    // Without the token, a large upload is refused before its body is sent (or read).
    let head = format!("PUT /objects/{id} HTTP/1.1\r\nContent-Length: 1000000\r\n\r\n");
    let (status, body) = raw(addr, head.as_bytes());
    assert_eq!((status, body.lines().next()), (401, Some("Unauthorized")));
    // Bodies other than objects are capped at 1 KiB.
    let head = "GET /refs HTTP/1.1\r\nAuthorization: Bearer k\r\nContent-Length: 5000\r\n\r\n";
    assert_eq!(raw(addr, head.as_bytes()).0, 413);
    // Paths are checked first too, and 405 lists the allowed methods.
    let (status, _) = raw(
        addr,
        b"PUT /refs/main HTTP/1.1\r\nAuthorization: Bearer k\r\nContent-Length: 64\r\n\r\n",
    );
    assert_eq!(status, 405);
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .write_all(b"DELETE /refs HTTP/1.1\r\nConnection: close\r\nAuthorization: Bearer k\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("\r\nAllow: GET\r\n"), "{response}");

    // `Expect: 100-continue`: the server says go ahead, then judges the body.
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .write_all(
            format!(
                "PUT /objects/{id} HTTP/1.1\r\nAuthorization: Bearer k\r\n\
                 Expect: 100-continue\r\nContent-Length: 5\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(line(&mut stream), "HTTP/1.1 100 Continue\r\n");
    assert_eq!(line(&mut stream), "\r\n");
    stream.write_all(b"hello").unwrap();
    assert!(line(&mut stream).starts_with("HTTP/1.1 400 "));
    // With a wrong token the final answer comes instead of `100 Continue`.
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .write_all(
            format!(
                "PUT /objects/{id} HTTP/1.1\r\nAuthorization: Bearer x\r\n\
                 Expect: 100-continue\r\nContent-Length: 5\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    assert!(line(&mut stream).starts_with("HTTP/1.1 401 "));
    server.stop();
}

/// Sends `request` and reads one answer, after which the connection may go on: its head and its body.
fn ask(stream: &mut TcpStream, request: &str) -> (String, String) {
    stream.write_all(request.as_bytes()).unwrap();
    next_answer(stream)
}

fn next_answer(stream: &mut TcpStream) -> (String, String) {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        let next = line(stream);
        assert!(!next.is_empty(), "the end after {head:?}");
        head.push_str(&next);
    }
    let length = head.split("Content-Length: ").nth(1).unwrap();
    let mut body = vec![0; length.lines().next().unwrap().parse().unwrap()];
    stream.read_exact(&mut body).unwrap();
    (head, String::from_utf8(body).unwrap())
}

/// Whether the other side has closed the connection, without a further answer.
fn is_over(stream: &mut TcpStream) -> bool {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    match stream.read(&mut [0]) {
        Ok(bytes) => bytes == 0,
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ),
    }
}

#[test]
fn a_connection_takes_request_after_request() {
    let tmp = TempDir::new();
    let (server, _, v1) = serve(&tmp, None);
    let connect = || TcpStream::connect(server.local_addr()).unwrap();
    let mut stream = connect();
    let keeps = |head: &str| {
        let keeps = head.contains("\r\nConnection: keep-alive\r\n");
        assert_ne!(keeps, head.contains("\r\nConnection: close\r\n"), "{head}");
        keeps
    };
    let has = format!("POST /objects/has HTTP/1.1\r\nContent-Length: 65\r\n\r\n{v1}\n");
    let get = "GET /refs/main HTTP/1.1\r\n\r\n";
    for (request, status, body) in [
        (get, "200", v1.to_string()),
        (has.as_str(), "200", "1".into()),
        ("DELETE /refs HTTP/1.1\r\n\r\n", "405", String::new()),
        ("GET /refs/none HTTP/1.1\r\n\r\n", "404", String::new()),
        (get, "200", v1.to_string()),
    ] {
        let (head, got) = ask(&mut stream, request);
        assert!(head.starts_with(&format!("HTTP/1.1 {status} ")), "{head}");
        assert!(got.starts_with(&body), "{got}");
        assert!(keeps(&head), "{head}");
    }
    // Two requests that arrive together.
    assert!(keeps(&ask(&mut stream, &format!("{get}{has}")).0));
    assert_eq!(next_answer(&mut stream).1.trim(), "1");
    // The client says that this is the last one.
    let last = "GET /refs/main HTTP/1.1\r\nConnection: x, Close\r\n\r\n";
    let (head, body) = ask(&mut stream, last);
    assert_eq!((keeps(&head), body.trim()), (false, &*v1.to_string()));
    assert!(is_over(&mut stream));
    // Neither do old clients send another one, nor is there a next one after a body that was not read.
    for last in [
        "GET /refs/main HTTP/1.0\r\n\r\n",
        "GET /refs/main HTTP/1.1\r\nContent-Length: 9999\r\n\r\n",
        "GET /nowhere HTTP/1.1\r\nContent-Length: 5\r\n\r\n",
        "GARBAGE\r\n\r\n",
    ] {
        let mut stream = connect();
        assert!(!keeps(&ask(&mut stream, last).0), "{last}");
        assert!(is_over(&mut stream), "{last}");
    }
    server.stop();
}

#[test]
fn idle_clients_make_room_for_others() {
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, None);
    // After 15 seconds, the server ends idle connections anyway. On a machine that is so busy, this shows nothing.
    let started = std::time::Instant::now();
    let in_time = || started.elapsed() < Duration::from_secs(12);
    let ask_all = |streams: &mut [TcpStream]| {
        for stream in streams.iter_mut() {
            stream
                .write_all(b"GET /refs/main HTTP/1.1\r\n\r\n")
                .unwrap();
        }
        for stream in streams {
            assert!(next_answer(stream).1.starts_with(&v1.to_string()));
        }
    };
    let connect = |_| TcpStream::connect(server.local_addr()).unwrap();
    let mut idle: Vec<_> = (0..64).map(connect).collect();
    // The first one is used again, so the second one has been idle for longest.
    for some in [0..1, 1..2, 2..64, 0..1] {
        if !in_time() {
            return;
        }
        ask_all(&mut idle[some]);
        // (A connection is idle a moment after its answer has come.)
        std::thread::sleep(Duration::from_millis(200));
    }
    let begun = std::time::Instant::now();
    assert_eq!(remote.remote_ref("main").unwrap(), Some(v1));
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert!(is_over(&mut idle.remove(1)));
    // The others are there.
    if in_time() {
        ask_all(&mut idle);
    }
    server.stop();
}

/// Clients that have connected and say nothing do not keep others out for as long as a request may take.
#[test]
fn silent_clients_make_room_for_others() {
    let tmp = TempDir::new();
    let (server, remote, v1) = serve(&tmp, None);
    let mut silent = vec![TcpStream::connect(server.local_addr()).unwrap()];
    std::thread::sleep(Duration::from_millis(200));
    silent.extend((1..64).map(|_| TcpStream::connect(server.local_addr()).unwrap()));
    std::thread::sleep(Duration::from_millis(1500));
    let begun = std::time::Instant::now();
    assert_eq!(remote.remote_ref("main").unwrap(), Some(v1));
    assert!(begun.elapsed() < Duration::from_secs(10));
    // It is the first one that has made room.
    assert!(is_over(&mut silent[0]));
    for stream in &mut silent[1..] {
        let answer = ask(stream, "GET /refs/main HTTP/1.1\r\n\r\n");
        assert!(answer.1.starts_with(&v1.to_string()));
    }
    server.stop();
}

#[test]
fn idle_connections_end_with_the_server() {
    for drains in [false, true] {
        let tmp = TempDir::new();
        let (server, _, _) = serve(&tmp, None);
        let mut idle = TcpStream::connect(server.local_addr()).unwrap();
        ask(&mut idle, "GET /refs/main HTTP/1.1\r\n\r\n");
        if drains {
            assert!(server.drain(Duration::from_secs(60)));
        } else {
            server.stop();
        }
        // (Otherwise it would end after 15 seconds.)
        assert!(is_over(&mut idle), "drain: {drains}");
    }
}

/// The answer of a server that takes further requests.
fn answer_and_stay(stream: &mut TcpStream, body: &str) {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
    stream.write_all((head + body).as_bytes()).unwrap();
}

/// Threads that share a repository do not open connections again and again.
#[test]
fn a_few_connections_wait_for_the_next_requests() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (arrived, arrivals) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (i, stream) in listener.incoming().enumerate() {
            let (mut stream, arrived) = (stream.unwrap(), arrived.clone());
            std::thread::spawn(move || {
                while !try_head_of(&mut stream).is_empty() {
                    let (go, may_go) = std::sync::mpsc::channel();
                    arrived.send((i, go)).unwrap();
                    may_go.recv().unwrap();
                    answer_and_stay(&mut stream, &"9a".repeat(32));
                }
            });
        }
    });
    let remote = RemoteRepository::new(&url).unwrap();
    // The connections of so many requests, all of which have come before the first answer goes.
    let at_once = |requests: usize| -> Vec<usize> {
        std::thread::scope(|scope| {
            let waiting: Vec<_> = (0..requests)
                .map(|_| {
                    let client = scope.spawn(|| remote.remote_ref("main").unwrap());
                    (client, arrivals.recv().unwrap())
                })
                .collect();
            let answered = waiting.into_iter().map(|(client, (connection, go))| {
                go.send(()).unwrap();
                client.join().unwrap();
                connection
            });
            answered.collect()
        })
    };
    assert_eq!(at_once(6), [0, 1, 2, 3, 4, 5]);
    // Four are kept, and the newest one goes first.
    assert_eq!(at_once(5), [5, 4, 3, 2, 6]);
}

/// A server may close an idle connection at any moment. The next request comes again on a new one, and
/// that is no attempt.
#[test]
fn a_connection_that_ends_while_it_is_idle_does_no_harm() {
    let id = CommitId::from_str(&"9a".repeat(32)).unwrap();
    let upload = [(id, vec![0; 8 << 20])];
    let small =
        |remote: &RemoteRepository| remote.remote_ref("main").map(|found| found == Some(id));
    let large = |remote: &RemoteRepository| remote.remote_write(&upload).map(|()| true);
    type Request<'a> = &'a dyn Fn(&RemoteRepository) -> Result<bool, Error>;
    let requests: [(&str, Request<'_>); 2] = [("small", &small), ("large", &large)];
    for (size, request) in requests {
        for moment in ["before", "at the head", "in the body", "after"] {
            // The first connection answers one request, the next four none at all.
            let (closed, is_closed) = std::sync::mpsc::channel();
            let (url, done) = mock(6, move |i, s| {
                let mut head = head_of(s);
                if i == 0 {
                    answer_and_stay(s, &id.to_string());
                    if moment == "before" {
                        s.shutdown(std::net::Shutdown::Both).unwrap();
                        closed.send(()).unwrap();
                        return head;
                    }
                    closed.send(()).unwrap();
                    if moment == "at the head" {
                        s.read_exact(&mut [0; 9]).unwrap();
                        return head;
                    }
                    head = head_of(s);
                    if size == "large" {
                        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
                        let taken = if moment == "after" { 8 << 20 } else { 1 << 20 };
                        s.read_exact(&mut vec![0; taken]).unwrap();
                    }
                } else if i == 5 {
                    if size == "large" {
                        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
                        drain_body(s, &head);
                    }
                    reply(s, "200 OK", &id.to_string());
                }
                head
            });
            let remote = RemoteRepository::new(&url).unwrap();
            assert!(small(&remote).unwrap());
            is_closed.recv().unwrap();
            assert!(request(&remote).unwrap(), "{size}, {moment}");
            let heads = done.join().unwrap();
            assert!(heads[1..].iter().all(|head| head == &heads[1]), "{heads:?}");
        }
    }
}

/// What a server says before it is asked, or something that is left of an answer, would be taken for the
/// answer to the next request.
#[test]
fn connections_are_kept_only_after_a_complete_answer() {
    let id = CommitId::from_str(&"9a".repeat(32)).unwrap();
    let body = id.to_string();
    let long = "x".repeat(70_000);
    let good = "HTTP/1.1 200 OK\r\nContent-Length: 64\r\n";
    for (answer, keeps) in [
        (format!("{good}\r\n{body}"), true),
        (format!("{good}Connection: keep-alive\r\n\r\n{body}"), true),
        (
            "HTTP/1.1 404 No\r\nContent-Length: 11\r\n\r\nRefNotFound".into(),
            true,
        ),
        (
            format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n40\r\n{body}\r\n0\r\n\r\n"
            ),
            true,
        ),
        (format!("{good}Connection: x, Close\r\n\r\n{body}"), false),
        (
            format!("HTTP/1.0 200 OK\r\nContent-Length: 64\r\n\r\n{body}"),
            false,
        ),
        (format!("{good}\r\n{body}HTTP/1.1 200 OK\r\n"), false),
        (
            format!("HTTP/1.1 500 No\r\nContent-Length: 70000\r\n\r\n{long}"),
            false,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 9999999\r\n\r\n".into(),
            false,
        ),
    ] {
        let sent = answer.clone();
        let (url, done) = mock(1, move |_, s| {
            head_of(s);
            s.write_all(sent.as_bytes()).unwrap();
            let next = try_head_of(s);
            if !next.is_empty() {
                reply(s, "404 Not Found", "RefNotFound");
            }
            next
        });
        let remote = RemoteRepository::new(&url).unwrap();
        let _ = remote.remote_ref("main");
        // Clones share the connection.
        let same = remote.clone().with_token("t").unwrap();
        if keeps {
            assert_eq!(same.remote_ref("other").unwrap(), None, "{answer}");
        }
        let next = done.join().unwrap().remove(0);
        assert_eq!(next.contains("/refs/other"), keeps, "{answer}");
    }
}

/// [`head_of`], nothing if the client closes the connection, also with a reset.
fn try_head_of(stream: &mut TcpStream) -> String {
    match stream.peek(&mut [0]) {
        Ok(1) => head_of(stream),
        _ => String::new(),
    }
}

#[test]
fn requests_say_who_sends_them_and_what_they_read() {
    let (url, done) = mock(1, |_, s| {
        let head = head_of(s);
        reply(s, "404 Not Found", "RefNotFound");
        head
    });
    let remote = RemoteRepository::new(&url).unwrap();
    assert_eq!(remote.remote_ref("main").unwrap(), None);
    let head = done.join().unwrap().remove(0);
    let agent = format!(
        "\r\nUser-Agent: chronograph/{}\r\n",
        env!("CARGO_PKG_VERSION")
    );
    assert!(head.contains(&agent), "{head}");
    assert!(head.contains("\r\nAccept-Encoding: identity\r\n"), "{head}");
}

#[test]
fn redirections_and_encodings_are_named() {
    let page = "Content-Length: 14\r\n\r\n<html>\n<head>\n";
    for (head, expected) in [
        (
            "301 Moved Permanently\r\nLocation: https://b.example/x\r\n",
            "HTTP 301: the server refers to \"https://b.example/x\"",
        ),
        ("302 Found\r\nlocation: /login\r\n", "\"/login\""),
        (
            "303 See Other\r\nLocation: /login\r\n",
            "the server refers to \"/login\"",
        ),
        ("307 T\r\nLocation: a\u{1b}[2J\r\n", "\"a\\u{1b}[2J\""),
        (
            "308 P\r\nContent-Encoding: gzip\r\nLocation: /b\r\n",
            "\"/b\"",
        ),
        ("302 Found\r\n", "HTTP 302: <html>"),
        ("304 Not Modified\r\nLocation: /b\r\n", "HTTP 304"),
        (
            "200 OK\r\nContent-Encoding: gzip\r\n",
            "HTTP 200: the answer has the Content-Encoding \"gzip\"",
        ),
        (
            "502 Bad Gateway\r\nContent-Encoding: br\r\n",
            "HTTP 502: the answer has the Content-Encoding \"br\"",
        ),
    ] {
        let error = answer(1, format!("HTTP/1.1 {head}{page}"))
            .remote_refs()
            .unwrap_err();
        assert!(
            matches!(&error, Error::Io { message, .. } if message.contains(expected)),
            "{head}: {error:?}"
        );
    }
    let id = "9a".repeat(32);
    let plain =
        format!("HTTP/1.1 200 OK\r\nContent-Encoding: Identity\r\nContent-Length: 64\r\n\r\n{id}");
    assert_eq!(
        answer(1, plain)
            .remote_ref("main")
            .unwrap()
            .unwrap()
            .to_string(),
        id
    );
}

#[test]
fn large_objects_travel_after_the_server_agrees() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let mut g = Graph::directed();
    for i in 0..60_000 {
        g.add_node(&format!("a-rather-long-node-name-{i:06}"))
            .unwrap();
    }
    let big = origin.publish("main", &g.commit("big"), None).unwrap();
    let size = packs::object(origin.path(), big.commit_id()).unwrap().len();
    assert!(
        size >= 1 << 20,
        "the object should need 100-continue: {size} bytes"
    );

    let target = Repository::init(tmp.join("target")).unwrap();
    let server = RepositoryServer::start(target, "127.0.0.1:0", Some("k".into())).unwrap();
    let remote = RemoteRepository::new(&server.url())
        .unwrap()
        .with_token("k")
        .unwrap();
    assert_eq!(origin.push(&remote, "main").unwrap(), big.commit_id());
    let wrong = RemoteRepository::new(&server.url())
        .unwrap()
        .with_token("nope")
        .unwrap();
    let next = commit_on_main(&origin, "next", |g| {
        for i in 0..60_000 {
            g.add_node(&format!("another-rather-long-node-{i:06}"))
                .unwrap();
        }
    });
    match origin.push(&wrong, "main") {
        Err(Error::Io { message, .. }) => assert!(message.contains("token"), "{message}"),
        other => panic!("expected an authorization failure, got {other:?}"),
    }
    assert_eq!(origin.push(&remote, "main").unwrap(), next);
    let copy = Repository::clone_from(&remote, tmp.join("copy")).unwrap();
    assert_eq!(copy.checkout("main").unwrap().node_count(), 120_000);
    server.stop();
}

/// Counts its connections to `to`, and fails with `error` instead of the first `failures` ones.
struct Tunnel {
    to: SocketAddr,
    attempts: Arc<AtomicUsize>,
    failures: usize,
    error: io::ErrorKind,
}

impl Connector for Tunnel {
    fn connect(&self, host: &str, port: u16, timeout: Duration) -> io::Result<Box<dyn Connection>> {
        assert_eq!((host, port), ("graphs.example.org", 443));
        if self.attempts.fetch_add(1, Ordering::SeqCst) < self.failures {
            return Err(io::Error::new(self.error, "no handshake"));
        }
        Ok(Box::new(TcpStream::connect_timeout(&self.to, timeout)?))
    }
}

/// An attempt to connect that fails has sent nothing, so what comes next is no answer to a request sent again.
#[test]
fn a_push_that_could_not_connect_at_first_is_not_sent_again() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let old = origin.publish("main", &base(), None).unwrap().commit_id();
    let new = commit_on_main(&origin, "next", |g| {
        g.add_node("next").unwrap();
    });
    let server = RepositoryServer::start(origin, "127.0.0.1:0", None).unwrap();
    let tunnel = Tunnel {
        to: server.local_addr(),
        attempts: Arc::default(),
        failures: 1,
        error: io::ErrorKind::ConnectionReset,
    };
    let remote = RemoteRepository::with_connector("https://graphs.example.org", tunnel).unwrap();
    match remote.remote_fast_forward("main", old) {
        Err(Error::NotFastForward {
            current, new: sent, ..
        }) => assert_eq!((current, sent), (new.to_string(), old.to_string())),
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// Like [`serve`], with a check of what is pushed. The last one is a handle of the served repository.
fn serve_checked(
    tmp: &TempDir,
    check: impl Fn(&Push<'_>) -> Result<(), String> + Send + Sync + 'static,
) -> (RepositoryServer, RemoteRepository, Repository) {
    let origin = Repository::init(tmp.join("origin")).unwrap();
    origin.publish("main", &base(), None).unwrap();
    let options = ServerOptions::new().with_check(check);
    let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options).unwrap();
    let origin = Repository::open(tmp.join("origin")).unwrap();
    let remote = RemoteRepository::new(&server.url()).unwrap();
    (server, remote, origin)
}

#[test]
fn a_server_checks_what_is_pushed() {
    let tmp = TempDir::new();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let (server, remote, origin) = serve_checked(&tmp, move |push| {
        let (name, next) = (push.name, push.pushed);
        assert_eq!(push.user, None);
        let held = push.held.map(Snapshot::node_count);
        seen.lock()
            .unwrap()
            .push((name.to_string(), held, next.node_count()));
        match next.node_count() {
            3 => Ok(()),
            4 => Err("four nodes\nare too many\n".into()),
            5 => Err("é".repeat(20_000)),
            _ => panic!("a bug with /a/path"),
        }
    });
    let v1 = origin.get_ref("main").unwrap();
    let a = Repository::clone_from(&remote, tmp.join("a")).unwrap();
    // What the ref holds already is not asked about.
    a.push(&remote, "main").unwrap();
    assert!(asked.lock().unwrap().is_empty());

    let v2 = commit_on_main(&a, "v2", |g| g.add_node("c").unwrap());
    assert_eq!(a.push(&remote, "main").unwrap(), v2);
    let v3 = commit_on_main(&a, "v3", |g| g.add_node("d").unwrap());
    match a.push(&remote, "main") {
        Err(Error::PushRejected { name, reason }) => {
            assert_eq!((&*name, &*reason), ("main", "four nodes\nare too many"));
        }
        other => panic!("{other:?}"),
    }
    assert!(
        origin.contains(v3),
        "the commits are stored before the check"
    );
    commit_on_main(&a, "v4", |g| g.add_node("e").unwrap());
    match a.push(&remote, "main") {
        Err(Error::PushRejected { name, reason }) => {
            assert_eq!(name, "main");
            assert!(reason.starts_with('é') && reason.ends_with("é…"));
        }
        other => panic!("{other:?}"),
    }
    commit_on_main(&a, "v5", |g| g.add_node("f").unwrap());
    let failed = a.push(&remote, "main").unwrap_err().to_string();
    assert!(
        failed.contains("the check of the server failed"),
        "{failed}"
    );
    assert!(!failed.contains("path"), "{failed}");
    assert_eq!(origin.get_ref("main").unwrap(), Some(v2));
    assert_ne!(v1, Some(v2));
    // The server goes on, and a new ref holds nothing.
    let empty = Repository::init(tmp.join("b")).unwrap();
    empty.pull(&remote, "main").unwrap();
    empty.update_ref("team/x", Some(v2), None).unwrap();
    empty.push(&remote, "team/x").unwrap();
    let main = |held, next| ("main".to_string(), Some(held), next);
    assert_eq!(
        *asked.lock().unwrap(),
        [
            main(2, 3),
            main(3, 4),
            main(3, 5),
            main(3, 6),
            ("team/x".to_string(), None, 3)
        ]
    );
    // A handle of the same directory has the files, and is not checked.
    a.push(&origin, "main").unwrap();
    server.stop();
}

/// A check that takes long holds up neither other refs nor local writers, and is asked again if one of
/// them has moved the ref meanwhile. A client that gives up earlier finds out by another push.
#[test]
fn a_check_may_take_long() {
    let tmp = TempDir::new();
    let (started, starts) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let (started, wait) = (Mutex::new(started), Mutex::new(wait));
    let (server, remote, origin) = serve_checked(&tmp, move |push| {
        if push.name == "main" {
            let held = push.held.map(Snapshot::commit_id);
            started.lock().unwrap().send(held).unwrap();
            wait.lock().unwrap().recv().unwrap();
        }
        Ok(())
    });
    let long = Duration::from_secs(60);
    let a = Repository::clone_from(&remote, tmp.join("a")).unwrap();
    let v1 = a.get_ref("main").unwrap();
    let v2 = commit_on_main(&a, "v2", |g| g.add_node("c").unwrap());
    let v3 = commit_on_main(&a, "v3", |g| g.add_node("d").unwrap());
    std::thread::scope(|scope| {
        let push = scope.spawn(|| a.push(&remote, "main"));
        assert_eq!(starts.recv_timeout(long).unwrap(), v1);
        a.update_ref("other", Some(v2), None).unwrap();
        a.push(&remote, "other").unwrap();
        origin.update_ref("main", Some(v2), v1).unwrap();
        go.send(()).unwrap();
        assert_eq!(starts.recv_timeout(long).unwrap(), Some(v2));
        go.send(()).unwrap();
        assert_eq!(push.join().unwrap().unwrap(), v3);
    });
    assert_eq!(origin.get_ref("main").unwrap(), Some(v3));

    let v4 = commit_on_main(&a, "v4", |g| g.add_node("e").unwrap());
    let mut patience = Duration::from_secs(1);
    let held = loop {
        let given_up = a.push(&remote.clone().with_timeout(patience), "main");
        assert!(matches!(given_up, Err(Error::Io { .. })), "{given_up:?}");
        match starts.recv_timeout(4 * patience) {
            Ok(held) => break held,
            // On a busy machine it has given up before the check began.
            Err(_) => patience *= 4,
        }
        assert!(patience < long, "no check has begun");
    };
    // It was one attempt, which the server has not given up.
    assert_eq!(held, Some(v3));
    assert_eq!(origin.get_ref("main").unwrap(), Some(v3));
    go.send(()).unwrap();
    assert!(server.drain(long));
    assert_eq!(origin.get_ref("main").unwrap(), Some(v4));
    assert!(starts.try_recv().is_err());
}

#[test]
fn https_goes_over_the_connections_of_a_connector() {
    let url = "https://graphs.example.org/team";
    match RemoteRepository::new(url) {
        Err(Error::InvalidArgument(why)) => assert!(why.contains("with_connector"), "{why}"),
        other => panic!("https:// without TLS: {other:?}"),
    }
    let tmp = TempDir::new();
    let (server, _, v1) = serve(&tmp, Some("t0ken"));
    let through = |url: &str, failures, error| {
        let attempts = Arc::new(AtomicUsize::new(0));
        let tunnel = Tunnel {
            to: server.local_addr(),
            attempts: Arc::clone(&attempts),
            failures,
            error,
        };
        let remote = RemoteRepository::with_connector(url, tunnel)
            .and_then(|remote| remote.with_token("t0ken"));
        (remote, attempts)
    };
    // The proxy that would take the prefix away is missing here.
    let url = url.trim_end_matches("/team");
    let (remote, connections) = through(url, 0, io::ErrorKind::Other);
    let remote = remote.unwrap();
    assert_eq!(remote.url(), url);
    let copy = Repository::clone_from(&remote, tmp.join("copy")).unwrap();
    assert_eq!(copy.get_ref("main").unwrap(), Some(v1));
    // More than 1 MiB, after `100 Continue`.
    let big = commit_on_main(&copy, "big", |g| {
        for i in 0..60_000 {
            g.add_node(&format!("a-rather-long-node-name-{i:06}"))
                .unwrap();
        }
    });
    assert_eq!(copy.push(&remote, "main").unwrap(), big);
    assert_eq!(copy.pull(&remote.clone(), "main").unwrap(), big);
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    // A connection that breaks during the handshake is worth another attempt, a refusal is not.
    let (remote, attempts) = through(url, 2, io::ErrorKind::ConnectionReset);
    assert_eq!(remote.unwrap().remote_refs().unwrap()[0].1, big);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    let (remote, attempts) = through(url, 2, io::ErrorKind::Other);
    let failed = remote.unwrap().remote_refs();
    assert!(
        matches!(&failed, Err(Error::Io { message, .. }) if message.contains("no handshake")),
        "{failed:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    let (plain, _) = through("http://graphs.example.org", 0, io::ErrorKind::Other);
    assert!(matches!(plain, Err(Error::InvalidArgument(_))));
    server.stop();
}

/// `main` of `repo` with two commits on it and their merge.
fn merge_on_main(repo: &Repository) -> [Snapshot; 3] {
    let base = repo.checkout("main").unwrap();
    let [ours, theirs] = ["ours", "theirs"].map(|name| {
        let mut w = base.branch();
        w.add_node(name).unwrap();
        w.commit(name)
    });
    let merged = merge(&ours, &theirs, "merge").unwrap();
    repo.publish("main", &merged, Some(base.commit_id()))
        .unwrap();
    [ours, theirs, merged]
}

/// The replication half of issue #461: the merged branch travels with the merge, in both
/// directions, and whoever gets it can undo its commits.
#[test]
fn what_a_merge_brought_in_can_be_reverted_on_another_machine() {
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, Some("t0ken"));
    let a = Repository::clone_from(&remote, tmp.join("a")).unwrap();
    let [_, theirs, merged] = merge_on_main(&a);
    a.push(&remote, "main").unwrap();
    let b = Repository::clone_from(&remote, tmp.join("b")).unwrap();
    let tip = b.checkout("main").unwrap();
    assert_eq!(tip.commit_id(), merged.commit_id());
    let side = b.load(theirs.commit_id()).unwrap();
    let undone = revert(&tip, side.version_id(), "undo").unwrap();
    assert!(undone.has_node("ours") && !undone.has_node("theirs"));
    b.publish("main", &undone, Some(tip.commit_id())).unwrap();
    b.push(&remote, "main").unwrap();
    // The same as without a repository.
    let expected = revert(&merged, theirs.version_id(), "undo").unwrap();
    assert_eq!(a.pull(&remote, "main").unwrap(), expected.commit_id());
    server.stop();
}

/// The listings published in docs/format.md ("Replication protocol").
#[test]
fn listings_name_merged_versions_to_clients_that_know_them() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    let root = origin.publish("main", &base(), None).unwrap().commit_id();
    let [ours, theirs, merged] = merge_on_main(&origin).map(|s| s.commit_id());
    let options = ServerOptions::new().with_token("w").with_read_token("r");
    let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options).unwrap();
    let ask = |method: &str, path: &str, headers: &str, body: &str| {
        let request = format!(
            "{method} /chain/{path} HTTP/1.1\r\nAuthorization: Bearer r\r\n{headers}\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        raw(server.local_addr(), request.as_bytes())
    };
    let get = |limit: usize, headers: &str| ask("GET", &format!("{merged}/{limit}"), headers, "");
    // Every commit on a line with its links, the nearest ones first.
    let all = format!("{merged} {ours} {theirs}\n{ours} {root}\n{theirs} {root}\n{root}\n");
    let new = "chronograph-object-format: 2\r\n";
    for headers in [new, "Chronograph-Object-Format: 3\r\n"] {
        assert_eq!(get(16, headers), (200, all.clone()));
        let two = all.lines().take(2).collect::<Vec<_>>().join("\n") + "\n";
        assert_eq!(get(2, headers), (200, two));
    }
    // Others get what they know: the line of parents.
    let old = format!("{merged}\n{ours}\n{root}\n");
    for headers in [
        "",
        "Chronograph-Object-Format: 1\r\n",
        "Chronograph-Object-Format: x\r\n",
    ] {
        assert_eq!(get(16, headers), (200, old.clone()));
        assert_eq!(
            get(2, headers),
            (200, format!("{merged}\n{ours}\nnext {root}\n"))
        );
    }
    // Several histories together.
    let ids = format!("{theirs}\n{ours}\n");
    let both = format!("{theirs} {root}\n{ours} {root}\n{root}\n");
    assert_eq!(ask("POST", "16", new, &ids), (200, both));
    let kind = |(status, body): (u16, String)| (status, body.lines().next().unwrap().to_string());
    let missing = format!("{}\n", "ab".repeat(32));
    for (method, path, body, status, first) in [
        ("POST", "1", ids.as_str(), 400, "InvalidArgument"),
        ("POST", "16", "x\n", 400, "InvalidArgument"),
        ("POST", "0", &ids, 400, "BadRequest"),
        ("POST", "4097", &ids, 400, "BadRequest"),
        ("POST", "16", &missing, 404, "CommitNotFound"),
        ("POST", "4096", &missing.repeat(4097), 413, "TooLarge"),
        ("GET", "16", "", 400, "BadRequest"),
        ("POST", &format!("{merged}/16"), "", 405, "MethodNotAllowed"),
        ("PUT", "16", "", 400, "BadRequest"),
    ] {
        let answer = kind(ask(method, path, new, body));
        assert_eq!(answer, (status, first.into()), "{method} {path}");
    }
    server.stop();
}

#[test]
fn listings_with_merges_are_checked() {
    let tmp = TempDir::new();
    let local = Repository::init(tmp.join("local")).unwrap();
    let id = |k: usize| format!("{k:064x}");
    let page = |lines: &[&[usize]]| -> String {
        let line = |ids: &&[usize]| ids.iter().map(|&k| id(k)).collect::<Vec<_>>().join(" ") + "\n";
        lines.iter().map(line).collect()
    };
    let format_errors = [
        (page(&[&[0, 1, 2], &[1, 3], &[2, 3]]), "ends early"),
        (page(&[&[0, 1, 2], &[1, 3], &[3]]), "ends early"),
        (page(&[&[0, 1, 2], &[1, 0], &[2, 1]]), "ends early"),
        (page(&[&[0, 1, 2], &[1, 2], &[2], &[2]]), "comes twice"),
        (page(&[&[0, 1, 2], &[1, 2], &[2], &[3]]), "nothing leads"),
        (page(&[&[1, 2], &[2]]), "another page"),
        // Closed and with a root, but going round in a circle.
        (page(&[&[0, 1, 2], &[1, 0], &[2]]), "comes twice"),
        (page(&[&[0, 1, 2], &[1, 2, 0], &[2]]), "comes twice"),
        (page(&[&[0, 1, 0], &[1]]), "comes twice"),
    ];
    let malformed = [
        page(&[&[0, 1, 2, 3], &[1], &[2], &[3]]),
        page(&[&[0, 1], &[1]]).replace(' ', "  "),
        page(&[&[0, 1], &[1]]).replace(' ', "\t"),
        page(&[&[0, 1], &[1]]) + "\n",
        page(&[&[0, 1], &[1]]) + "next " + &id(2) + "\n",
        page(&[&[0, 1], &[1]]).replacen('0', "O", 1),
        id(0) + "\nnext " + &id(1) + "\nnext " + &id(2) + "\n",
        id(0) + "\nnext " + &id(1) + "\n" + &id(2) + "\n",
    ];
    let fetch = |answer: String| {
        let tip = id(0);
        let (url, done) = mock(2, move |i, s| {
            let head = head_of(s);
            reply(s, "200 OK", if i == 0 { &tip } else { &answer });
            head
        });
        let result = local.fetch(&RemoteRepository::new(&url).unwrap(), "main");
        let requests = done.join().unwrap();
        // Every request says what the client reads.
        assert!(
            requests
                .iter()
                .all(|r| r.contains("Chronograph-Object-Format: 2\r\n"))
        );
        result.unwrap_err()
    };
    for (answer, words) in format_errors {
        let error = fetch(answer.clone());
        assert!(
            matches!(&error, Error::InvalidFormat(m) if m.contains(words)),
            "{words}: {error:?}\n{answer}"
        );
    }
    for answer in malformed {
        let error = fetch(answer.clone());
        assert!(
            matches!(&error, Error::Io { message, .. } if message.contains("malformed history")),
            "{error:?}\n{answer}"
        );
    }
}

/// A server that leaves out what was merged, or names something else, is found out by the object.
#[test]
fn a_dishonest_listing_of_a_merge_is_detected() {
    let tmp = TempDir::new();
    let origin = Repository::init(tmp.join("origin")).unwrap();
    origin.publish("main", &base(), None).unwrap();
    let [ours, theirs, merged] = merge_on_main(&origin).map(|s| s.commit_id());
    // The client has both sides, so that nothing else is missing.
    let local = Repository::init(tmp.join("local")).unwrap();
    for (name, id) in [("ours", ours), ("theirs", theirs)] {
        origin.update_ref(name, Some(id), None).unwrap();
        local.pull(&origin, name).unwrap();
    }
    let object = origin.remote_read(&[merged]).unwrap().remove(0);
    let root = origin.log(ours).unwrap()[0].id;
    let rest = format!("{ours} {root}\n{theirs} {root}\n{root}\n");
    let without: String = rest
        .lines()
        .step_by(2)
        .map(|l| l.to_string() + "\n")
        .collect();
    for (listing, honest) in [
        (format!("{merged} {ours} {theirs}\n{rest}"), true),
        (format!("{merged} {ours}\n{without}"), false),
        (format!("{merged}\n{ours}\n{root}\n"), false),
        (format!("{merged} {theirs} {ours}\n{rest}"), false),
        (format!("{merged} {ours} {ours}\n{without}"), false),
    ] {
        let mut frame = (object.len() as u64).to_le_bytes().to_vec();
        frame.extend_from_slice(&object);
        let (url, done) = mock(3, move |i, s| {
            let head = head_of(s);
            drain_body(s, &head);
            match i {
                0 => reply(s, "200 OK", &format!("{merged}\n")),
                1 => reply(s, "200 OK", &listing),
                _ => {
                    let head =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", frame.len());
                    s.write_all(&[head.as_bytes(), &frame].concat()).unwrap();
                }
            }
            head
        });
        let client = local.clone_to(tmp.join("client")).unwrap();
        let result = client.fetch(&RemoteRepository::new(&url).unwrap(), "main");
        done.join().unwrap();
        if honest {
            assert_eq!(result.unwrap(), merged);
        } else {
            assert!(
                matches!(&result, Err(Error::InvalidFormat(m)) if m.contains("does not continue")),
                "{result:?}"
            );
        }
        assert_eq!(client.contains(merged), honest);
        std::fs::remove_dir_all(client.path()).unwrap();
    }
}

/// Clients also take the listings of servers that do not know merges. Here the header by which a
/// client says that it does gets lost on the way.
#[test]
fn servers_that_do_not_know_merges_can_be_read() {
    let tmp = TempDir::new();
    let (server, remote, _) = serve(&tmp, None);
    let origin = Repository::open(tmp.join("origin")).unwrap();
    // More than two pages.
    let mut line = vec![origin.checkout("main").unwrap()];
    for k in 0..60 {
        line.push(line[k].branch().commit(&k.to_string()));
    }
    let tip = &line[60];
    origin
        .publish("main", tip, Some(line[0].commit_id()))
        .unwrap();
    let address = server.local_addr();
    let through_proxy = |requests: usize| {
        let (url, done) = mock(requests, move |_, client| {
            let head = head_of(client);
            let body = drain_body(client, &head);
            let lines = head.split_inclusive("\r\n");
            let kept: String = lines.filter(|l| !l.starts_with("Chronograph-")).collect();
            let kept = kept.replacen("\r\n", "\r\nConnection: close\r\n", 1);
            let mut server = TcpStream::connect(address).unwrap();
            server
                .write_all(&[kept.as_bytes(), &body].concat())
                .unwrap();
            let mut answer = Vec::new();
            server.read_to_end(&mut answer).unwrap();
            client.write_all(&answer).unwrap();
            head.lines().next().unwrap().to_string()
        });
        (RemoteRepository::new(&url).unwrap(), done)
    };
    // The ref, pages of 16, 32 and 13 commits, and one batch of objects.
    let (proxy, done) = through_proxy(5);
    let copy = Repository::init(tmp.join("copy")).unwrap();
    assert_eq!(copy.fetch(&proxy, "main").unwrap(), tip.commit_id());
    assert_eq!(copy.log(tip.commit_id()).unwrap().len(), 61);
    let requests = done.join().unwrap();
    assert_eq!(requests.iter().filter(|r| r.contains("/chain/")).count(), 3);
    // A merge that such a server has cannot be there without its other side.
    let [_, theirs, merged] = merge_on_main(&origin).map(|s| s.commit_id());
    let (proxy, done) = through_proxy(3);
    let error = copy.fetch(&proxy, "main").unwrap_err();
    assert!(matches!(&error, Error::InvalidFormat(m) if m.contains("does not continue")));
    done.join().unwrap();
    assert!(!copy.contains(merged));
    assert_eq!(copy.fetch(&remote, "main").unwrap(), merged);
    assert!(copy.contains(theirs));
    server.stop();
}

/// Runs this program again with a library that packs after every write (see `tests/repository.rs`).
#[test]
fn everything_holds_with_packs() {
    const SWITCH: &str = "CHRONOGRAPH_TEST_PACKS";
    if std::env::var_os(SWITCH).is_some() || !cfg!(debug_assertions) {
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env(SWITCH, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
}
