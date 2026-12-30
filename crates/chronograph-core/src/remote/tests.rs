use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::client::{EXPECT_THRESHOLD, Failure};
use super::connect::{TcpConnector, unless_reset};
use super::framing::{check_token, io_err, parse_length, read_line, wire};
use super::server::{CHECKS_KEPT, MAX_KEPT, Open, Reply, State, credential, same_secret};
use super::{RemoteRepository, RepositoryServer, ServerOptions};
use crate::cancel::{self, CancelToken};
use crate::error::Error;
use crate::graph::{Graph, Snapshot};
use crate::repo::{CommitId, Remote, Repository, sha256};

#[test]
fn prefer_the_address_that_answered_but_allow_a_change() {
    let a = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = TcpListener::bind("127.0.0.1:0").unwrap();
    let (a, b_addr) = (a.local_addr().unwrap(), b.local_addr().unwrap());
    let tcp = TcpConnector::new();
    let peer = |addresses: &[SocketAddr]| {
        let connect = |address| TcpStream::connect_timeout(&address, Duration::from_secs(30));
        let stream = tcp.open_with(addresses, connect).unwrap();
        stream.peer_addr().unwrap()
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
            Error::PushRejected {
                name: "n".into(),
                reason: "why\n\nmore".into(),
            },
            422,
            "PushRejected\nwhy\n\nmore\nn",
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
    let mut g = Graph::directed();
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

/// A connection waits for its next request, but not for long (0.5 s in these tests).
#[test]
fn an_idle_connection_ends() {
    let dir = std::env::temp_dir().join(format!("chronograph-idle-{}", std::process::id()));
    let repo = Repository::init(&dir).unwrap();
    let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
    let mut stream = TcpStream::connect(server.local_addr()).unwrap();
    let limit = Some(Duration::from_secs(30));
    stream.set_read_timeout(limit).unwrap();
    stream.write_all(b"GET /healthz HTTP/1.1\r\n\r\n").unwrap();
    let begun = Instant::now();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(
        answer.contains("\r\nConnection: keep-alive\r\n"),
        "{answer}"
    );
    assert!(begun.elapsed() >= Duration::from_millis(400));
    server.stop();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A connection that has been idle for long (0.1 s in these tests) is not used again, open or not.
#[test]
fn an_old_connection_is_not_used_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = RemoteRepository::new(&format!("http://{}", listener.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        [(); 2].map(|()| {
            let mut stream = listener.accept().unwrap().0;
            assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
            let answer = b"HTTP/1.1 404 No\r\nContent-Length: 11\r\n\r\nRefNotFound";
            stream.write_all(answer).unwrap();
            stream
        })
    });
    let remote = remote.unwrap();
    assert_eq!(remote.remote_ref("main").unwrap(), None);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(remote.remote_ref("main").unwrap(), None);
    server.join().unwrap();
}

/// A server keeps in memory what its refs hold, for the next checks, but nothing that was refused, and not more
/// and more refs.
#[test]
fn a_server_forgets_what_its_checks_have_loaded() {
    let dir = std::env::temp_dir().join(format!("chronograph-loaded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // How often the version that `main` holds was another one than the version accepted before.
    let anew = Arc::new(AtomicUsize::new(0));
    let (counter, accepted) = (Arc::clone(&anew), Mutex::new(None));
    let options = ServerOptions::new().with_check(move |push| {
        let (name, held, next) = (push.name, push.held, push.pushed);
        // The two belong to one history.
        assert!(held.is_none_or(|held| next.ancestor(held.version_id()).is_ok()));
        if name == "main" {
            let before = accepted.lock().unwrap().replace(next.version_id());
            let again = held.is_some() && before != held.map(Snapshot::version_id);
            counter.fetch_add(usize::from(again), Ordering::Relaxed);
        }
        let refused = name.starts_with("refused/");
        if refused { Err("no".into()) } else { Ok(()) }
    });
    let origin = Repository::init(dir.join("origin")).unwrap();
    let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options).unwrap();
    let remote = RemoteRepository::new(&server.url()).unwrap();
    let local = Repository::init(dir.join("local")).unwrap();
    let remembered = || server.shared.repo.remembered();
    let push = |name: &str, graph: &Snapshot| {
        let id = local.store(graph).unwrap();
        let held = local.get_ref(name).unwrap();
        local.update_ref(name, Some(id), held).unwrap();
        local.push(&remote, name).is_ok()
    };
    let next = |graph: &Snapshot, node: usize| {
        let mut g = graph.branch();
        g.add_node(&node.to_string()).unwrap();
        g.commit("next")
    };
    let mut tip = Graph::directed().commit("first");
    assert!(push("main", &tip));
    for i in 0..3 {
        assert!(!push(&format!("refused/{i}"), &next(&tip, i)));
    }
    assert_eq!(remembered(), 1);
    // Each has two versions, the second with one node.
    let most = 2 * (MAX_KEPT + CHECKS_KEPT);
    for i in 0..most / 2 + 4 {
        let another = next(&Graph::directed().commit(&format!("root {i}")), i);
        assert!(push(&format!("team/{i}"), &another));
        assert!(remembered() <= most, "{} after {i}", remembered());
    }
    // From now on, `main` is what was pushed last, and is never loaded again.
    for i in 0..CHECKS_KEPT + 4 {
        tip = next(&tip, i);
        assert!(push("main", &tip));
        assert_eq!(anew.load(Ordering::Relaxed), 1);
    }
    assert!(remembered() > CHECKS_KEPT + 4);
    server.stop();
    std::fs::remove_dir_all(dir).unwrap();
}

/// Two pushes to one ref can end in the other order than they moved it.
#[test]
fn a_server_keeps_what_the_ref_holds() {
    let dir = std::env::temp_dir().join(format!("chronograph-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = Repository::init(&dir).unwrap();
    let old = Graph::directed().commit("old");
    let mut g = old.branch();
    g.add_node("a").unwrap();
    let new = g.commit("new");
    let first = repo.publish("main", &old, None).unwrap().commit_id();
    let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
    let shared = &server.shared;
    let kept = || {
        let kept = shared.kept.lock().unwrap();
        let tips = kept.tips.iter().map(|(_, tip)| tip.commit_id());
        tips.collect::<Vec<_>>()
    };
    shared.settle("main", old.clone());
    assert_eq!(kept(), [first]);
    shared.repo.publish("main", &new, Some(first)).unwrap();
    shared.settle("main", new.clone());
    shared.settle("main", old);
    assert_eq!(kept(), [new.commit_id()]);
    server.stop();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pending_signal_stops_the_request_that_moves_the_ref() {
    let dir = std::env::temp_dir().join(format!("chronograph-signal-{}", std::process::id()));
    let repo = Repository::init(&dir).unwrap();
    repo.publish("main", &Graph::directed().commit("first"), None)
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
    let mut g = Graph::directed();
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
    let busy = Open {
        stream: None,
        state: State::Executing,
    };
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
