//! Durable repositories: content-addressed commit IDs, store and load across handles,
//! compare-and-swap refs under contention, corruption detection and replication.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use chronograph_core::{
    CommitId, Error, GcOptions, GcReport, Graph, Remote, Repository, Snapshot, Value, diff, merge,
};
use common::Rng;

/// A fresh, empty directory under the system temporary directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!(
            "chronograph-repo-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A random history with attributes and timestamps, built deterministically from `seed`.
fn history(seed: u64, commits: usize) -> Vec<Snapshot> {
    let mut rng = Rng::new(seed);
    let mut g = Graph::new(!seed.is_multiple_of(3));
    let ids = ["a", "b", "c", "d", "e"];
    let mut out = Vec::new();
    let mut clock = 0;
    for i in 0..commits {
        for _ in 0..1 + rng.below(4) {
            let (u, v) = (*rng.pick(&ids), *rng.pick(&ids));
            let _ = match rng.below(6) {
                0 => g.add_node(u),
                1 => g.remove_node(u),
                2 => g.add_edge(u, v, rng.below(5)),
                3 => g.set_weight(u, v, rng.below(5)),
                4 => g.set_node_attr(u, "k", vec![Value::Int(rng.below(3) as i64), Value::Null]),
                _ => g.set_edge_attr(u, v, "w", rng.below(3) as f64 / 2.0),
            };
        }
        let message = format!("commit {i}");
        out.push(if rng.below(2) == 0 {
            clock += rng.below(3) as i64;
            g.commit_at(&message, clock).unwrap()
        } else {
            g.commit(&message)
        });
    }
    out
}

#[test]
fn commit_ids_identify_histories() {
    let a = history(7, 25);
    let b = history(7, 25);
    for (x, y) in a.iter().zip(&b) {
        assert!(!x.same_lineage(y));
        assert_eq!(x.commit_id(), y.commit_id());
    }
    let ids: std::collections::BTreeSet<CommitId> = a.iter().map(Snapshot::commit_id).collect();
    assert_eq!(ids.len(), a.len(), "every commit has its own ID");
    // Any difference in message, timestamp or content changes the ID.
    let tip = a.last().unwrap();
    let mut w = tip.branch();
    let same = w.commit("next");
    let mut w2 = tip.branch();
    let other_message = w2.commit("other");
    let mut w3 = tip.branch();
    let timed = w3.commit_at("next", 1_000).unwrap();
    let mut w4 = tip.branch();
    w4.add_node("zz").unwrap();
    let changed = w4.commit("next");
    let all = [
        same.commit_id(),
        other_message.commit_id(),
        timed.commit_id(),
        changed.commit_id(),
    ];
    let distinct: std::collections::BTreeSet<_> = all.iter().collect();
    assert_eq!(distinct.len(), 4);
    // A root's ID depends only on its content, message and timestamp.
    let root = &a[0];
    let copy = Snapshot::from_bytes(&root.to_bytes()).unwrap();
    assert_eq!(copy.commit_id(), root.commit_id());
    // Display and parsing round-trip; malformed IDs are rejected.
    let id = tip.commit_id();
    assert_eq!(id.to_string().parse::<CommitId>().unwrap(), id);
    for bad in ["", "abc", &"A".repeat(64), &"g".repeat(64), &"0".repeat(63)] {
        assert!(matches!(
            bad.parse::<CommitId>(),
            Err(Error::InvalidArgument(_))
        ));
    }
}

#[test]
fn store_and_load_round_trip_across_handles() {
    let tmp = TempDir::new("roundtrip");
    let repo = Repository::init(tmp.path("r")).unwrap();
    for seed in 0..4 {
        let versions = history(seed, 30);
        let tip = versions.last().unwrap();
        let id = repo.store(tip).unwrap();
        assert_eq!(id, tip.commit_id());
        assert!(versions.iter().all(|v| repo.contains(v.commit_id())));
        // A fresh handle (as another process would) rebuilds the history from disk.
        let fresh = Repository::open(tmp.path("r")).unwrap();
        let loaded = fresh.load(id).unwrap();
        assert_eq!(loaded.to_bytes(), tip.to_bytes());
        assert_eq!(loaded.depth(), tip.depth());
        let timeline: Vec<_> = loaded
            .timeline()
            .iter()
            .map(|e| (e.1, e.2.to_string()))
            .collect();
        let original: Vec<_> = tip
            .timeline()
            .iter()
            .map(|e| (e.1, e.2.to_string()))
            .collect();
        assert_eq!(timeline, original);
        for v in &versions {
            let old = fresh.load(v.commit_id()).unwrap();
            assert!(
                old.same_lineage(&loaded),
                "loads of one handle share a lineage"
            );
            assert_eq!(old.to_bytes(), v.to_bytes());
        }
        let log = fresh.log(id).unwrap();
        assert_eq!(log.len(), versions.len());
        assert_eq!(log[0].parent, None);
        assert!(log.windows(2).all(|w| w[1].parent == Some(w[0].id)));
        assert!(fresh.is_ancestor(versions[3].commit_id(), id).unwrap());
        assert!(!fresh.is_ancestor(id, versions[3].commit_id()).unwrap());
    }
    assert!(matches!(
        repo.load("0".repeat(64).parse().unwrap()),
        Err(Error::CommitNotFound(_))
    ));
    assert!(matches!(
        Repository::open(tmp.path("missing")),
        Err(Error::Io { .. })
    ));
}

#[test]
fn loaded_branches_merge_like_in_memory_ones() {
    let tmp = TempDir::new("branches");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let base = g.commit("base");
    let mut left = base.branch();
    left.add_edge("a", "b", 1).unwrap();
    let left = repo.publish("left", &left.commit("left"), None).unwrap();
    let mut right = base.branch();
    right.add_edge("b", "c", 2).unwrap();
    let right = repo.publish("right", &right.commit("right"), None).unwrap();
    let fresh = Repository::open(tmp.path("r")).unwrap();
    let (l, r) = (
        fresh.checkout("left").unwrap(),
        fresh.checkout("right").unwrap(),
    );
    let merged = merge(&l, &r, "merge").unwrap();
    assert_eq!(
        merged.content_digest(),
        merge(&left, &right, "merge").unwrap().content_digest()
    );
    assert_eq!(diff(&l, &r).unwrap(), diff(&left, &right).unwrap());
    let refs: Vec<String> = fresh.refs().unwrap().into_iter().map(|(n, _)| n).collect();
    assert_eq!(refs, ["left", "right"]);
}

#[test]
fn refs_compare_and_swap() {
    let tmp = TempDir::new("cas");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let versions = history(3, 3);
    let (a, b) = (
        repo.store(&versions[0]).unwrap(),
        repo.store(&versions[2]).unwrap(),
    );
    repo.update_ref("team/main", Some(a), None).unwrap();
    assert_eq!(repo.get_ref("team/main").unwrap(), Some(a));
    assert!(matches!(
        repo.update_ref("team/main", Some(b), None),
        Err(Error::RefConflict { .. })
    ));
    match repo.update_ref("team/main", Some(b), Some(b)) {
        Err(Error::RefConflict {
            name,
            expected,
            actual,
        }) => {
            assert_eq!(name, "team/main");
            assert_eq!(expected, Some(b.to_string()));
            assert_eq!(actual, Some(a.to_string()));
        }
        other => panic!("{other:?}"),
    }
    repo.update_ref("team/main", Some(b), Some(a)).unwrap();
    assert_eq!(repo.refs().unwrap(), vec![("team/main".to_string(), b)]);
    repo.update_ref("team/main", None, Some(b)).unwrap();
    assert_eq!(repo.get_ref("team/main").unwrap(), None);
    let missing: CommitId = "1".repeat(64).parse().unwrap();
    assert!(matches!(
        repo.update_ref("x", Some(missing), None),
        Err(Error::CommitNotFound(_))
    ));
    for bad in [
        "", "/x", "x/", "a//b", "..", ".hidden", "x.lock", "a b", "con", "nul.txt", "é",
    ] {
        assert!(
            matches!(repo.get_ref(bad), Err(Error::InvalidArgument(_))),
            "{bad:?}"
        );
    }
    assert!(matches!(repo.checkout("nope"), Err(Error::RefNotFound(_))));
    // A held lock makes writers wait, then fail.
    let lock = tmp.path("r").join("refs").join("held.lock");
    std::fs::write(&lock, "other writer").unwrap();
    let impatient = Repository::open(tmp.path("r"))
        .unwrap()
        .with_lock_timeout(Duration::from_millis(50));
    assert!(matches!(
        impatient.update_ref("held", Some(a), None),
        Err(Error::Locked(_))
    ));
    std::fs::remove_file(&lock).unwrap();
    impatient.update_ref("held", Some(a), None).unwrap();
}

#[test]
fn concurrent_publishers_never_lose_updates() {
    let tmp = TempDir::new("concurrent");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    let mut g = Graph::directed();
    g.add_node("root").unwrap();
    let start = repo.publish("main", &g.commit("start"), None).unwrap();
    let start_id = start.commit_id();
    let (writers, rounds) = (6, 15);
    let path = Arc::new(path);
    let handles: Vec<_> = (0..writers)
        .map(|w| {
            let path = Arc::clone(&path);
            std::thread::spawn(move || {
                // One handle per writer, as separate processes would have.
                let repo = Repository::open(&*path).unwrap();
                for k in 0..rounds {
                    let base = repo.get_ref("main").unwrap().unwrap();
                    let mut g = repo.load(base).unwrap().branch();
                    let node = format!("w{w}-{k}");
                    g.add_node(&node).unwrap();
                    g.add_edge("root", &node, 1).unwrap();
                    repo.publish("main", &g.commit(&node), Some(base)).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let fresh = Repository::open(&*path).unwrap();
    let tip = fresh.checkout("main").unwrap();
    assert_eq!(tip.node_count(), 1 + writers * rounds);
    assert_eq!(tip.out_degree("root").unwrap(), writers * rounds);
    let log = fresh.log(tip.commit_id()).unwrap();
    assert_eq!(log.len(), 1 + writers * rounds);
    assert_eq!(log[0].id, start_id);
}

type Edit = fn(&mut Graph);

fn commit(on: &Snapshot, message: &str, edit: Edit) -> Snapshot {
    let mut w = on.branch();
    edit(&mut w);
    w.commit(message)
}

/// Points `main` at `to`, whatever it holds.
fn point_main(repo: &Repository, to: CommitId) {
    let from = repo.get_ref("main").unwrap();
    repo.update_ref("main", Some(to), from).unwrap();
}

#[test]
fn a_stale_publish_never_replays_what_its_base_holds() {
    let cases: [(&str, Edit, Edit); 4] = [
        (
            "node",
            |g| g.add_node("b").unwrap(),
            |g| g.remove_node("b").unwrap(),
        ),
        (
            "weight",
            |g| g.set_weight("a", "z", 5).unwrap(),
            |g| g.set_weight("a", "z", 1).unwrap(),
        ),
        (
            "node attribute",
            |g| g.set_node_attr("a", "k", 1i64).unwrap(),
            |g| g.remove_node_attr("a", "k").unwrap(),
        ),
        (
            "edge attribute",
            |g| g.set_edge_attr("a", "z", "k", 1i64).unwrap(),
            |g| g.remove_edge_attr("a", "z", "k").unwrap(),
        ),
    ];
    for (what, edit, undo) in cases {
        let tmp = TempDir::new("stale");
        let repo = Repository::init(tmp.path("r")).unwrap();
        let mut g = Graph::directed();
        g.add_nodes(["a", "z"]).unwrap();
        g.add_edge("a", "z", 1).unwrap();
        let root = repo.publish("main", &g.commit("root"), None).unwrap();
        // One change committed twice, for two refs: one commit ID, two versions.
        repo.publish("draft", &commit(&root, "edit", edit), None)
            .unwrap();
        let base = repo
            .publish("main", &commit(&root, "edit", edit), Some(root.commit_id()))
            .unwrap();
        let loaded = repo.checkout("main").unwrap();
        assert_eq!(base.commit_id(), loaded.commit_id());
        assert!(!base.same_version(&loaded));
        // Another writer takes the change back while this one adds two commits to the base.
        let undone = repo.store(&commit(&loaded, "undo", undo)).unwrap();
        let mine = |on: &Snapshot| {
            let first = commit(on, "mine 1", |g| g.add_node("c").unwrap());
            commit(&first, "mine 2", |g| g.add_node("d").unwrap())
        };
        let expected = mine(&repo.load(undone).unwrap()).commit_id();
        // Through this handle's versions, or those of another handle (another lineage).
        let elsewhere = Repository::open(repo.path()).unwrap();
        for start in [&base, &loaded, &elsewhere.load(base.commit_id()).unwrap()] {
            // The base may also be named by an older commit.
            for named in [&base, &root] {
                point_main(&repo, undone);
                let out = repo
                    .publish("main", &mine(start), Some(named.commit_id()))
                    .unwrap();
                assert_eq!(out.commit_id(), expected, "{what}");
                let fresh = Repository::open(repo.path()).unwrap();
                assert_eq!(fresh.get_ref("main").unwrap(), Some(expected));
                assert_eq!(
                    fresh.checkout("main").unwrap().content_digest(),
                    out.content_digest()
                );
                // The result belongs to the lineage that this handle loads.
                assert!(out.same_lineage(&repo.checkout("main").unwrap()));
            }
        }
        // Without a shared commit there is nothing to replay on.
        let unrelated = Graph::directed().commit("unrelated");
        assert!(matches!(
            repo.publish("main", &unrelated, Some(root.commit_id())),
            Err(Error::UnrelatedLineage)
        ));
    }
}

/// A history of node attributes as plain data: `(message, node -> (before, after))` per commit.
/// Two of them are one commit exactly when they are equal.
#[derive(Clone, Debug, PartialEq)]
struct History(Vec<(&'static str, Changes)>);

type Changes = BTreeMap<&'static str, (Option<i64>, Option<i64>)>;

impl History {
    fn root() -> History {
        History(vec![("root", Changes::new())])
    }

    fn values(&self) -> BTreeMap<&'static str, Option<i64>> {
        let all = self.0.iter().flat_map(|(_, changes)| changes);
        all.map(|(&node, &(_, after))| (node, after)).collect()
    }

    /// Commits `changes`, or nothing if one conflicts: a change applies where the value is the one it
    /// starts from, and is done already where the value is its result.
    fn commit(&mut self, message: &'static str, changes: &Changes) -> Option<()> {
        let held = self.values();
        let mut net = Changes::new();
        for (&node, &(before, after)) in changes {
            let now = held.get(node).copied().flatten();
            if now != after {
                if now != before {
                    return None;
                }
                net.insert(node, (now, after));
            }
        }
        self.0.push((message, net));
        Some(())
    }

    /// What a publish of `self` on the commit that its first `base` commits make leaves in a ref that
    /// holds `tip`: `None` for a conflict.
    fn published_on(&self, tip: &History, base: usize) -> Option<History> {
        let shared = tip.0.iter().zip(&self.0).take_while(|(x, y)| x == y);
        let own = shared.count().max(base);
        let mut out = tip.clone();
        for (message, changes) in &self.0[own..] {
            out.commit(message, changes)?;
        }
        Some(out)
    }

    /// The first `n` commits.
    fn first(&self, n: usize) -> History {
        History(self.0[..n].to_vec())
    }

    /// The history as a snapshot of a new lineage.
    fn build(&self) -> Snapshot {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b"]).unwrap();
        let mut last = g.commit(self.0[0].0);
        for (message, changes) in &self.0[1..] {
            for (node, (_, after)) in changes {
                match after {
                    Some(v) => g.set_node_attr(node, "v", *v).unwrap(),
                    None => g.remove_node_attr(node, "v").unwrap(),
                }
            }
            last = g.commit(message);
        }
        last
    }
}

/// Publishes from random versions, stale or not, some of them built independently with equal
/// commits, while the ref also moves back: the ref holds what the model says, commit by commit.
#[test]
fn stale_publishes_match_a_model_of_histories() {
    let (mut replays, mut conflicts) = (0, 0);
    for seed in 0..3 {
        let tmp = TempDir::new("model");
        let path = tmp.path("r");
        let repo = Repository::init(&path).unwrap();
        let mut rng = Rng::new(seed);
        let mut tip = History::root();
        let first = repo.publish("main", &tip.build(), None).unwrap();
        // Versions a writer may start from, in several lineages, with their histories.
        let mut known = vec![(first, tip.clone())];
        for _ in 0..60 {
            let (mut mine, start) = rng.pick(&known).clone();
            let mut model = start.clone();
            for _ in 0..1 + rng.below(3) {
                let node = *rng.pick(&["a", "b"]);
                let before = model.values().get(node).copied().flatten();
                let after = *rng.pick(&[None, Some(1), Some(2)]);
                let message = *rng.pick(&["x", "y"]);
                let mut w = mine.branch();
                match after {
                    Some(v) => w.set_node_attr(node, "v", v).unwrap(),
                    None if before.is_some() => w.remove_node_attr(node, "v").unwrap(),
                    None => {}
                }
                mine = w.commit(message);
                model
                    .commit(message, &Changes::from([(node, (before, after))]))
                    .unwrap();
            }
            assert_eq!(mine.commit_id(), model.build().commit_id());
            // The base is where the writer started, or an older commit.
            let base = 1 + rng.below(start.0.len() as u64) as usize;
            let base_id = start.first(base).build().commit_id();
            let result = repo.publish("main", &mine, Some(base_id));
            match (result, model.published_on(&tip, base)) {
                (Ok(out), Some(expected)) => {
                    assert_eq!(out.commit_id(), expected.build().commit_id());
                    replays += usize::from(expected != model);
                    tip = expected;
                    known.push((out, tip.clone()));
                }
                (Err(Error::ReplayConflict { .. }), None) => conflicts += 1,
                (result, expected) => panic!("seed {seed}: {result:?}, not {expected:?}"),
            }
            let id = tip.build().commit_id();
            assert_eq!(repo.get_ref("main").unwrap(), Some(id));
            match rng.below(4) {
                0 => known.push((repo.load(id).unwrap(), tip.clone())),
                1 => {
                    let other = Repository::open(&path).unwrap();
                    known.push((other.load(id).unwrap(), tip.clone()));
                }
                2 => known.push((tip.build(), tip.clone())),
                _ => {
                    // The other writers withdraw some commits.
                    tip = tip.first(1 + rng.below(tip.0.len() as u64) as usize);
                    point_main(&repo, tip.build().commit_id());
                }
            }
        }
    }
    assert!(replays > 30 && conflicts > 10, "{replays} {conflicts}");
}

#[test]
fn corruption_is_detected() {
    let tmp = TempDir::new("corrupt");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let versions = history(11, 5);
    let id = repo.store(versions.last().unwrap()).unwrap();
    // Every object of the history, flipped at its start, middle and end or truncated, is caught
    // by a fresh handle, which has to read the whole history.
    for v in &versions {
        let hex = v.commit_id().to_string();
        let object = tmp
            .path("r")
            .join("objects")
            .join(&hex[..2])
            .join(&hex[2..]);
        let original = std::fs::read(&object).unwrap();
        let mut damaged: Vec<Vec<u8>> = [0, original.len() / 2, original.len() - 1]
            .into_iter()
            .map(|i| {
                let mut b = original.clone();
                b[i] ^= 1;
                b
            })
            .collect();
        damaged.push(original[..original.len() - 1].to_vec());
        for bytes in damaged {
            std::fs::write(&object, &bytes).unwrap();
            let fresh = Repository::open(tmp.path("r")).unwrap();
            assert!(
                matches!(fresh.load(id), Err(Error::InvalidFormat(ref m)) if m.contains("corrupted")),
                "damage to {hex} went unnoticed"
            );
        }
        std::fs::write(&object, &original).unwrap();
    }
    let fresh = Repository::open(tmp.path("r")).unwrap();
    assert_eq!(fresh.load(id).unwrap().commit_id(), id);
    std::fs::write(tmp.path("r").join("refs").join("bad"), "not an id").unwrap();
    assert!(matches!(fresh.get_ref("bad"), Err(Error::InvalidFormat(_))));
    std::fs::write(
        tmp.path("r").join("CHRONOGRAPH-REPOSITORY"),
        "something else",
    )
    .unwrap();
    assert!(matches!(
        Repository::open(tmp.path("r")),
        Err(Error::Io { .. })
    ));
}

/// Writes the object of a commit `id` whose header names `parent`: a corrupted one, because its
/// content does not match its ID.
fn forge(repo: &Repository, id: &str, parent: &str) -> CommitId {
    let mut bytes = b"CHRCOMIT\x01\x00\x01".to_vec();
    bytes.extend((0..32).map(|i| u8::from_str_radix(&parent[2 * i..2 * i + 2], 16).unwrap()));
    let dir = repo.path().join("objects").join(&id[..2]);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(&id[2..]), bytes).unwrap();
    id.parse().unwrap()
}

#[test]
fn corrupted_headers_that_lead_in_circles_are_detected() {
    let tmp = TempDir::new("circles");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let root = repo.store(&Graph::directed().commit("root")).unwrap();
    let other = Repository::init(tmp.path("other")).unwrap();
    let id = |shape: usize, k: usize| format!("{shape:032x}{k:032x}");
    let mut shape = 0;
    for tail in 0..6 {
        for length in 1..8 {
            // Commits 0, 1, ... each on the next one, and the last one on commit `tail`.
            shape += 1;
            let last = tail + length - 1;
            for k in 0..=last {
                let parent = if k == last { tail } else { k + 1 };
                forge(&repo, &id(shape, k), &id(shape, parent));
            }
            let first: CommitId = id(shape, 0).parse().unwrap();
            let failures = [
                repo.is_ancestor(root, first).map(|_| ()),
                repo.remote_chain(first, 16).map(|_| ()),
                // On the way there, whatever the page size.
                repo.remote_chain(first, last + 1).map(|_| ()),
                {
                    point_main(&repo, first);
                    repo.push(&other, "main").map(|_| ())
                },
                repo.clone_to(tmp.path("copy")).map(|_| ()),
                repo.update_ref("next", Some(root), None).and_then(|()| {
                    // Moving a ref asks for the ancestry, too.
                    let moved = repo.remote_fast_forward("next", first).map(|_| ());
                    repo.update_ref("next", None, Some(root))?;
                    moved
                }),
            ];
            for (i, failure) in failures.into_iter().enumerate() {
                assert!(
                    matches!(&failure, Err(Error::InvalidFormat(m)) if m.contains("leads back")),
                    "tail {tail}, length {length}, call {i}: {failure:?}"
                );
            }
            // A commit before the circle is found all the same.
            let last: CommitId = id(shape, last).parse().unwrap();
            assert!(repo.is_ancestor(last, first).unwrap());
        }
    }
    assert_eq!(other.refs().unwrap(), []);
}

#[test]
fn push_pull_fetch_and_clone() {
    let tmp = TempDir::new("replication");
    let origin = Repository::init(tmp.path("origin")).unwrap();
    let versions = history(5, 12);
    let mine = Repository::init(tmp.path("mine")).unwrap();
    mine.publish("main", &versions[5], None).unwrap();
    assert_eq!(mine.push(&origin, "main").unwrap(), versions[5].commit_id());
    assert_eq!(
        origin.get_ref("main").unwrap(),
        Some(versions[5].commit_id())
    );
    // A fast-forward push copies only what is missing.
    mine.publish("main", &versions[11], Some(versions[5].commit_id()))
        .unwrap();
    mine.push(&origin, "main").unwrap();
    assert!(origin.contains(versions[8].commit_id()));
    // Clone, then diverge on both sides.
    let theirs = origin.clone_to(tmp.path("theirs")).unwrap();
    let base = theirs.checkout("main").unwrap();
    let mut t = base.branch();
    t.add_node("theirs-only").unwrap();
    theirs
        .publish("main", &t.commit("theirs"), Some(base.commit_id()))
        .unwrap();
    theirs.push(&origin, "main").unwrap();
    let mut m = versions[11].branch();
    m.add_node("mine-only").unwrap();
    let local = mine
        .publish("main", &m.commit("mine"), Some(versions[11].commit_id()))
        .unwrap();
    assert!(matches!(
        mine.push(&origin, "main"),
        Err(Error::NotFastForward { .. })
    ));
    assert!(matches!(
        mine.pull(&origin, "main"),
        Err(Error::NotFastForward { .. })
    ));
    // Fetch, merge the local work into the remote tip (a merge commit's only parent is `ours`,
    // so the result descends from the remote) and push again.
    let remote_tip = mine.fetch(&origin, "main").unwrap();
    let remote = mine.load(remote_tip).unwrap();
    let merged = merge(&remote, &local, "merge").unwrap();
    mine.publish("main", &merged, Some(local.commit_id()))
        .unwrap();
    mine.push(&origin, "main").unwrap();
    assert_eq!(theirs.pull(&origin, "main").unwrap(), merged.commit_id());
    let final_state = theirs.checkout("main").unwrap();
    assert!(final_state.has_node("theirs-only") && final_state.has_node("mine-only"));
    // Rebasing onto the remote tip works as well.
    let mut more = merged.branch();
    more.add_node("later").unwrap();
    let more = mine
        .publish("main", &more.commit("later"), Some(merged.commit_id()))
        .unwrap();
    let mut t2 = theirs.checkout("main").unwrap().branch();
    t2.add_node("theirs-later").unwrap();
    theirs
        .publish("main", &t2.commit("theirs later"), Some(merged.commit_id()))
        .unwrap();
    theirs.push(&origin, "main").unwrap();
    let remote = mine.load(mine.fetch(&origin, "main").unwrap()).unwrap();
    let rebased = chronograph_core::rebase(&more, &remote).unwrap();
    mine.publish("main", &rebased, Some(more.commit_id()))
        .unwrap();
    mine.push(&origin, "main").unwrap();
    let synced = origin.checkout("main").unwrap();
    assert!(synced.has_node("later") && synced.has_node("theirs-later"));
    assert!(matches!(
        mine.push(&origin, "nope"),
        Err(Error::RefNotFound(_))
    ));
}

/// The integer value of node attribute `counter.value` (0 if absent).
fn counter(s: &Snapshot) -> i64 {
    match s.node_attr("counter", "value").unwrap() {
        Some(Value::Int(n)) => n,
        _ => 0,
    }
}

/// Adds 1 to the counter in ref `name`, and creates what is missing.
fn count(repo: &Repository, name: &str) -> Snapshot {
    repo.update(name, |tip| {
        let mut g = tip.map_or_else(Graph::directed, |t| t.branch());
        if !g.has_node("counter") {
            g.add_node("counter")?;
        }
        g.set_node_attr("counter", "value", tip.map_or(0, counter) + 1)?;
        Ok::<_, Error>(g.commit("count"))
    })
    .unwrap()
}

#[test]
fn concurrent_updates_are_serializable() {
    let dir = TempDir::new("update");
    let path = dir.path("r");
    let repo = Repository::init(&path).unwrap();
    let mut g = Graph::directed();
    g.add_node("counter").unwrap();
    repo.publish("c", &g.commit("start"), None).unwrap();
    let (threads, rounds) = (6, 12);
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let path = path.clone();
            std::thread::spawn(move || {
                let repo = Repository::open(&path).unwrap();
                for _ in 0..rounds {
                    repo.update("c", |tip| {
                        let tip = tip.expect("the ref exists");
                        let mut w = tip.branch();
                        w.set_node_attr("counter", "value", counter(tip) + 1)?;
                        Ok::<_, Error>(w.commit("increment"))
                    })
                    .unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    // Read-modify-write through publish would collapse concurrent increments (both sides make
    // the same change); update re-runs them on the new tip, so none is lost.
    let tip = repo.checkout("c").unwrap();
    assert_eq!(counter(&tip), threads * rounds);
    assert_eq!(
        repo.log(tip.commit_id()).unwrap().len(),
        1 + (threads * rounds) as usize
    );
}

#[test]
fn update_creates_refs_skips_no_ops_and_rejects_foreign_versions() {
    let dir = TempDir::new("update-edge");
    let repo = Repository::init(dir.path("r")).unwrap();
    let created = repo
        .update("new", |tip| {
            assert!(tip.is_none());
            let mut g = Graph::undirected();
            g.add_node("x")?;
            Ok::<_, Error>(g.commit("create"))
        })
        .unwrap();
    assert_eq!(repo.get_ref("new").unwrap(), Some(created.commit_id()));
    // Returning the tip itself writes nothing.
    let same = repo
        .update("new", |tip| Ok::<_, Error>(tip.unwrap().clone()))
        .unwrap();
    assert_eq!(same.commit_id(), created.commit_id());
    // Commits count, not versions: another handle's version of the tip is the tip, too.
    let twin = Repository::open(repo.path())
        .unwrap()
        .checkout("new")
        .unwrap();
    assert!(!twin.same_lineage(&created));
    repo.update("new", |_| Ok::<_, Error>(twin.clone()))
        .unwrap();
    assert_eq!(repo.get_ref("new").unwrap(), Some(created.commit_id()));
    let grown = commit(&twin, "grown", |g| g.add_node("w").unwrap());
    repo.update("new", |_| Ok::<_, Error>(grown.clone()))
        .unwrap();
    assert_eq!(repo.get_ref("new").unwrap(), Some(grown.commit_id()));
    repo.update_ref("new", Some(created.commit_id()), Some(grown.commit_id()))
        .unwrap();
    // A version that does not descend from the tip is rejected, and the ref is unchanged.
    let sibling = {
        let mut w = repo.load(created.commit_id()).unwrap().branch();
        w.add_node("y").unwrap();
        w.commit("sibling")
    };
    let mut later = repo.checkout("new").unwrap().branch();
    later.add_node("z").unwrap();
    let later = repo
        .publish("new", &later.commit("later"), Some(created.commit_id()))
        .unwrap();
    let err = repo
        .update("new", |_| Ok::<_, Error>(sibling.clone()))
        .unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");
    let unrelated = repo
        .update("new", |_| Ok::<_, Error>(Graph::directed().commit("other")))
        .unwrap_err();
    assert!(
        matches!(unrelated, Error::UnrelatedLineage),
        "{unrelated:?}"
    );
    assert_eq!(repo.get_ref("new").unwrap(), Some(later.commit_id()));
    // The closure's own error aborts the update.
    let aborted = repo.update("new", |_| {
        Err::<Snapshot, _>(Error::InvalidArgument("stop".into()))
    });
    assert!(matches!(aborted, Err(Error::InvalidArgument(m)) if m == "stop"));
}

#[test]
fn one_handle_keeps_one_lineage_per_history() {
    let tmp = TempDir::new("lineage");
    let repo = Repository::init(tmp.path("r")).unwrap();
    // Two independently built roots with equal commits, and a child of the second.
    let r1 = Graph::directed().commit("root");
    let r2 = Graph::directed().commit("root");
    let mut w = r2.branch();
    w.add_node("A").unwrap();
    let child = w.commit("child");
    assert_eq!(r1.commit_id(), child.parent().unwrap().commit_id());
    assert!(!r1.same_lineage(&child));
    repo.store(&r1).unwrap();
    repo.store(&child).unwrap();
    let check = |root: &Snapshot, tip: &Snapshot| {
        assert!(root.is_ancestor_of(tip));
        assert_eq!(diff(root, tip).unwrap().added_nodes, [Arc::from("A")]);
        assert_eq!(tip.parent().unwrap().version_id(), root.version_id());
    };
    let root = repo.load(r1.commit_id()).unwrap();
    let tip = repo.load(child.commit_id()).unwrap();
    assert!(root.same_version(&r1), "the lineage stored first is kept");
    check(&root, &tip);
    // Publishing on the loaded tip continues the same lineage.
    let mut w = tip.branch();
    w.add_node("B").unwrap();
    let next = repo.publish("main", &w.commit("next"), None).unwrap();
    let loaded = repo.load(next.commit_id()).unwrap();
    assert!(tip.is_ancestor_of(&loaded) && root.is_ancestor_of(&loaded));
    // Cold loads running at the same time through one handle agree on one lineage.
    for round in 0..20 {
        repo.forget();
        let ids = [r1.commit_id(), child.commit_id(), next.commit_id()];
        let loads: Vec<[Snapshot; 3]> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|k| {
                    let repo = &repo;
                    scope.spawn(move || {
                        // Each worker loads the history in another order.
                        let order = [[0, 1, 2], [2, 1, 0], [1, 2, 0], [2, 0, 1]][k];
                        let mut out: [Option<Snapshot>; 3] = [None, None, None];
                        for i in order {
                            out[i] = Some(repo.load(ids[i]).unwrap());
                        }
                        out.map(Option::unwrap)
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        for [root, tip, last] in &loads {
            check(root, tip);
            assert!(tip.is_ancestor_of(last), "round {round}");
            assert_eq!(root.version_id(), loads[0][0].version_id(), "round {round}");
            assert_eq!(tip.version_id(), loads[0][1].version_id(), "round {round}");
            assert_eq!(last.version_id(), loads[0][2].version_id(), "round {round}");
        }
    }
}

/// Run in a child process (the working directory is process-wide): a handle opened with a
/// relative path keeps addressing that repository after the working directory changes.
#[test]
fn relative_paths_are_resolved_when_a_handle_is_created() {
    const CHILD: &str = "CHRONOGRAPH_TEST_CWD_CHILD";
    let name = "relative_paths_are_resolved_when_a_handle_is_created";
    if let Ok(other) = std::env::var(CHILD) {
        let first = std::env::current_dir().unwrap();
        let opened = Repository::open("repo").unwrap();
        let created = Repository::init("repo").unwrap();
        assert_eq!(opened.path(), first.join("repo"));
        assert_eq!(created.path(), first.join("repo"));
        let main = opened.get_ref("main").unwrap();
        std::env::set_current_dir(&other).unwrap();
        for repo in [&opened, &created] {
            assert_eq!(repo.path(), first.join("repo"));
            assert_eq!(repo.get_ref("main").unwrap(), main);
            assert_eq!(repo.refs().unwrap().len(), 1);
        }
        let tip = opened.checkout("main").unwrap();
        let mut w = tip.branch();
        w.add_node("published").unwrap();
        opened
            .publish("main", &w.commit("from the child"), main)
            .unwrap();
        // A handle opened now addresses the directory of the new working directory.
        assert_eq!(
            Repository::open("repo").unwrap().get_ref("main").unwrap(),
            {
                Repository::open(std::path::Path::new(&other).join("repo"))
                    .unwrap()
                    .get_ref("main")
                    .unwrap()
            }
        );
        return;
    }
    let tmp = TempDir::new("cwd");
    let (a, b) = (tmp.path("a"), tmp.path("b"));
    let mut tips = Vec::new();
    for (dir, node) in [(&a, "in-a"), (&b, "in-b")] {
        let repo = Repository::init(dir.join("repo")).unwrap();
        let mut g = Graph::directed();
        g.add_node(node).unwrap();
        tips.push(repo.publish("main", &g.commit(node), None).unwrap());
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env(CHILD, &b)
        .current_dir(&a)
        .status()
        .unwrap();
    assert!(status.success(), "the child process failed");
    let in_a = Repository::open(a.join("repo"))
        .unwrap()
        .checkout("main")
        .unwrap();
    assert!(in_a.has_node("in-a") && in_a.has_node("published"));
    let in_b = Repository::open(b.join("repo")).unwrap();
    assert_eq!(in_b.get_ref("main").unwrap(), Some(tips[1].commit_id()));
    assert!(!in_b.checkout("main").unwrap().has_node("published"));
}

#[test]
fn a_clone_into_an_existing_repository_moves_all_refs_or_none() {
    let tmp = TempDir::new("clone-all");
    let origin = Repository::init(tmp.path("origin")).unwrap();
    let root = Graph::directed().commit("root");
    let id = |s: &Snapshot| Some(s.commit_id());
    let add = |repo: &Repository, name: &str, message: &str| {
        let tip = repo.checkout(name).unwrap();
        let next = commit(&tip, message, |_| {});
        repo.publish(name, &next, id(&tip)).unwrap().commit_id()
    };
    for name in ["a", "b", "c"] {
        origin.publish(name, &root, None).unwrap();
    }
    let copy = origin.clone_to(tmp.path("copy")).unwrap();
    // `a` and `c` could move, but `b` diverged.
    let new_a = add(&origin, "a", "new a");
    let new_b = add(&origin, "b", "new b");
    let new_c = add(&origin, "c", "new c");
    let local = add(&copy, "b", "local b");
    let before = copy.refs().unwrap();
    for _ in 0..2 {
        match origin.clone_to(tmp.path("copy")) {
            Err(Error::NotFastForward { name, current, new }) => assert_eq!(
                (name, current, new),
                ("b".to_string(), local.to_string(), new_b.to_string())
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(copy.refs().unwrap(), before);
    }
    // Once `b` is resolved, the same call completes the copy.
    copy.update_ref("b", Some(root.commit_id()), Some(local))
        .unwrap();
    origin.clone_to(tmp.path("copy")).unwrap();
    assert_eq!(
        copy.refs().unwrap(),
        [("a", new_a), ("b", new_b), ("c", new_c)].map(|(n, i)| (n.to_string(), i))
    );
    // A name that cannot be created here keeps the others back, too.
    let later = add(&origin, "a", "later a");
    for (theirs, ours) in [("x", "x/y"), ("z/y", "z"), ("Main", "main")] {
        origin.publish(theirs, &root, None).unwrap();
        copy.publish(ours, &root, None).unwrap();
        assert!(
            matches!(
                origin.clone_to(tmp.path("copy")),
                Err(Error::Io { .. } | Error::InvalidArgument(_))
            ),
            "{theirs}"
        );
        assert_eq!(copy.get_ref("a").unwrap(), Some(new_a), "{theirs}");
        copy.update_ref(ours, None, id(&root)).unwrap();
        origin.clone_to(tmp.path("copy")).unwrap();
        assert_eq!(copy.get_ref("a").unwrap(), Some(later), "{theirs}");
        copy.update_ref("a", Some(new_a), Some(later)).unwrap();
    }
}

#[test]
fn clones_use_the_lock_timeout_of_the_destination_handle() {
    let tmp = TempDir::new("clone-lock");
    let source = Repository::init(tmp.path("source"))
        .unwrap()
        .with_lock_timeout(Duration::ZERO);
    let versions = history(4, 3);
    source.publish("main", &versions[2], None).unwrap();
    // An empty destination whose ref is locked by another writer.
    let dest = tmp.path("dest");
    Repository::init(&dest).unwrap();
    let lock = dest.join("refs").join("main.lock");
    std::fs::write(&lock, "other writer").unwrap();
    let started = std::time::Instant::now();
    assert!(matches!(source.clone_to(&dest), Err(Error::Locked(_))));
    let impatient = Repository::open(&dest)
        .unwrap()
        .with_lock_timeout(Duration::ZERO);
    assert!(matches!(
        impatient.copy_refs_from(&source),
        Err(Error::Locked(_))
    ));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the default timeout of 10 seconds was used"
    );
    std::fs::remove_file(&lock).unwrap();
    let copy = source.clone_to(&dest).unwrap();
    assert_eq!(copy.get_ref("main").unwrap(), Some(versions[2].commit_id()));
    // The copy keeps the timeout of the handle it was cloned from.
    std::fs::write(&lock, "other writer").unwrap();
    let started = std::time::Instant::now();
    assert!(matches!(
        copy.update_ref("main", None, Some(versions[2].commit_id())),
        Err(Error::Locked(_))
    ));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn nested_ref_directories_do_not_outlive_their_refs() {
    let tmp = TempDir::new("nested");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let refs = tmp.path("r").join("refs");
    let a = repo.store(&history(9, 2)[1]).unwrap();
    // Deleting the last nested ref frees the parent name.
    repo.update_ref("team/main", Some(a), None).unwrap();
    repo.update_ref("team/main", None, Some(a)).unwrap();
    assert!(!refs.join("team").exists());
    assert_eq!(repo.get_ref("team").unwrap(), None);
    repo.update_ref("team", Some(a), None).unwrap();
    repo.update_ref("team", None, Some(a)).unwrap();
    // Deleting an absent nested ref creates nothing.
    repo.update_ref("team/main", None, None).unwrap();
    assert!(!refs.join("team").exists());
    assert!(matches!(
        repo.update_ref("team/main", None, Some(a)),
        Err(Error::RefConflict { actual: None, .. })
    ));
    // Empty directories left behind (by an earlier version, or a crash) are no refs and are
    // reclaimed.
    std::fs::create_dir_all(refs.join("team").join("deep")).unwrap();
    assert_eq!(repo.get_ref("team").unwrap(), None);
    assert_eq!(repo.get_ref("team/deep/x").unwrap(), None);
    assert_eq!(repo.refs().unwrap(), []);
    repo.update_ref("team", Some(a), None).unwrap();
    assert_eq!(repo.refs().unwrap(), [("team".to_string(), a)]);
    // A ref and a ref nested below it cannot coexist, in either order.
    assert_eq!(repo.get_ref("team/x").unwrap(), None);
    assert!(matches!(
        repo.update_ref("team/x", Some(a), None),
        Err(Error::Io { .. })
    ));
    repo.update_ref("crew/x", Some(a), None).unwrap();
    repo.update_ref("crew/y/z", Some(a), None).unwrap();
    assert!(matches!(
        repo.update_ref("crew", Some(a), None),
        Err(Error::Io { .. })
    ));
    // The name of a directory of refs is no ref: deleting it is a no-op that keeps the refs in
    // it, and expecting a commit there is a conflict.
    let before = repo.refs().unwrap();
    for name in ["crew", "crew/y"] {
        repo.update_ref(name, None, None).unwrap();
        assert!(matches!(
            repo.update_ref(name, None, Some(a)),
            Err(Error::RefConflict { actual: None, .. })
        ));
    }
    assert_eq!(repo.refs().unwrap(), before);
    for name in ["crew.lock", "crew/y.lock"] {
        assert!(!refs.join(name).exists(), "{name}");
    }
    repo.update_ref("crew/y/z", None, Some(a)).unwrap();
    assert!(refs.join("crew").is_dir() && !refs.join("crew").join("y").exists());
    assert_eq!(
        repo.refs().unwrap(),
        [("crew/x".to_string(), a), ("team".to_string(), a)]
    );
}

#[test]
fn names_that_differ_only_in_case_never_share_a_ref() {
    let tmp = TempDir::new("case");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let refs = tmp.path("r").join("refs");
    let versions = history(13, 3);
    let ids: Vec<CommitId> = versions.iter().map(|s| repo.store(s).unwrap()).collect();
    repo.update_ref("main", Some(ids[0]), None).unwrap();
    repo.update_ref("Team/Alpha", Some(ids[1]), None).unwrap();
    let before = repo.refs().unwrap();
    assert_eq!(
        before,
        [
            ("Team/Alpha".to_string(), ids[1]),
            ("main".to_string(), ids[0])
        ]
    );
    for (name, beside, held) in [
        ("MAIN", "\"main\"", ids[0]),
        ("Main", "\"main\"", ids[0]),
        ("MAIN/x", "\"main\"", ids[0]),
        ("Team/ALPHA", "\"Team/Alpha\"", ids[1]),
        ("team/Alpha", "\"Team\"", ids[1]),
        ("team/beta", "\"Team\"", ids[1]),
        ("TEAM", "\"Team\"", ids[1]),
    ] {
        // It is no ref, although the file of the other may open under this name.
        assert_eq!(repo.get_ref(name).unwrap(), None, "{name}");
        assert!(matches!(repo.checkout(name), Err(Error::RefNotFound(_))));
        for new in [None, Some(ids[2])] {
            let stale = repo.update_ref(name, new, Some(held));
            assert!(
                matches!(stale, Err(Error::RefConflict { actual: None, .. })),
                "{name}: {stale:?}"
            );
        }
        repo.update_ref(name, None, None).unwrap();
        // It cannot be created on any file system.
        let created = [
            repo.update_ref(name, Some(ids[2]), None),
            repo.publish(name, &versions[2], None).map(|_| ()),
            repo.update(name, |_| Ok::<_, Error>(versions[2].clone()))
                .map(|_| ()),
        ];
        for result in created {
            match result {
                Err(Error::InvalidArgument(m)) => assert!(m.contains(beside), "{name}: {m}"),
                other => panic!("{name}: {other:?}"),
            }
        }
        assert_eq!(repo.refs().unwrap(), before, "{name}");
    }
    // The refused names left no directory and no lock.
    let mut left: Vec<_> = std::fs::read_dir(&refs)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["Team", "main"]);
    // Names that differ in more than case are other names, and a deleted ref frees its own.
    repo.update_ref("Team/Alphabet", Some(ids[2]), None)
        .unwrap();
    repo.update_ref("main", None, Some(ids[0])).unwrap();
    repo.update_ref("MAIN", Some(ids[1]), None).unwrap();
    assert_eq!(repo.get_ref("main").unwrap(), None);
    // So does an empty directory left behind.
    std::fs::create_dir_all(refs.join("Crew").join("Deep")).unwrap();
    repo.update_ref("crew/x", Some(ids[0]), None).unwrap();
    let names: Vec<String> = repo.refs().unwrap().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["MAIN", "Team/Alpha", "Team/Alphabet", "crew/x"]);
    // The lock file of ref `x` cannot become a ref in another spelling.
    assert!(matches!(
        repo.update_ref("x.LOCK", Some(ids[0]), None),
        Err(Error::InvalidArgument(_))
    ));
}

/// Where a file system tells case apart, earlier versions could create refs whose names differ only in
/// case: they stay separate refs that can be read, moved and deleted.
#[test]
fn refs_that_differ_only_in_case_stay_usable_where_they_exist() {
    let tmp = TempDir::new("both-cases");
    let refs = tmp.path("r").join("refs");
    if cfg!(windows) {
        // An empty directory of NTFS can be told to tell case apart.
        std::fs::create_dir_all(&refs).unwrap();
        let _ = std::process::Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&refs)
            .arg("enable")
            .output();
    }
    let repo = Repository::init(tmp.path("r")).unwrap();
    let versions = history(14, 3);
    let ids: Vec<CommitId> = versions.iter().map(|s| repo.store(s).unwrap()).collect();
    std::fs::write(refs.join("main"), format!("{}\n", ids[0])).unwrap();
    std::fs::write(refs.join("MAIN"), format!("{}\n", ids[1])).unwrap();
    if std::fs::read_dir(&refs).unwrap().count() == 1 {
        return; // This file system ignores case: the two cannot both exist.
    }
    let both = |upper, lower| [("MAIN".to_string(), upper), ("main".to_string(), lower)];
    assert_eq!(repo.refs().unwrap(), both(ids[1], ids[0]));
    assert_eq!(repo.get_ref("main").unwrap(), Some(ids[0]));
    assert_eq!(
        repo.checkout("MAIN").unwrap().commit_id(),
        versions[1].commit_id()
    );
    repo.update_ref("main", Some(ids[2]), Some(ids[0])).unwrap();
    assert_eq!(repo.refs().unwrap(), both(ids[1], ids[2]));
    assert!(matches!(
        repo.update_ref("main", Some(ids[0]), None),
        Err(Error::RefConflict {
            actual: Some(_),
            ..
        })
    ));
    repo.update_ref("main", None, Some(ids[2])).unwrap();
    assert_eq!(repo.refs().unwrap(), [("MAIN".to_string(), ids[1])]);
    // Once it is gone, it cannot come back beside the other.
    assert!(matches!(
        repo.update_ref("main", Some(ids[0]), None),
        Err(Error::InvalidArgument(_))
    ));
    // Both cannot be copied: the copy may be on a file system that ignores case.
    std::fs::write(refs.join("main"), format!("{}\n", ids[0])).unwrap();
    match repo.clone_to(tmp.path("copy")) {
        Err(Error::InvalidArgument(m)) => {
            assert!(m.contains("\"MAIN\" and \"main\""), "{m}");
        }
        other => panic!("{other:?}"),
    }
    let copy = Repository::open(tmp.path("copy")).unwrap();
    assert_eq!(copy.refs().unwrap(), []);
}

#[test]
fn parent_and_nested_refs_race_without_spurious_failures() {
    let tmp = TempDir::new("nested-race");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    let a = repo.store(&history(10, 1)[0]).unwrap();
    let rounds = 150;
    let workers: Vec<_> = ["p", "p/c", "p/d/e"]
        .into_iter()
        .map(|name| {
            let path = path.clone();
            std::thread::spawn(move || {
                let repo = Repository::open(&path).unwrap();
                let mut created = 0;
                for _ in 0..rounds {
                    match repo.update_ref(name, Some(a), None) {
                        Ok(()) => {
                            created += 1;
                            repo.update_ref(name, None, Some(a)).unwrap();
                        }
                        // The parent or a nested ref exists at that moment.
                        Err(Error::Io { .. }) => {}
                        Err(e) => panic!("{name}: {e}"),
                    }
                }
                created
            })
        })
        .collect();
    let created: Vec<usize> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert!(created.iter().sum::<usize>() > 0, "{created:?}");
    assert_eq!(repo.refs().unwrap(), []);
    // Every name is usable again.
    for name in ["p/c", "p"] {
        repo.update_ref(name, Some(a), None).unwrap();
        repo.update_ref(name, None, Some(a)).unwrap();
    }
}

#[test]
fn loads_read_only_what_the_handle_does_not_remember() {
    let tmp = TempDir::new("warm");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let versions = history(12, 4);
    let tip = versions.last().unwrap().commit_id();
    repo.store(versions.last().unwrap()).unwrap();
    let object = |id: CommitId| {
        let hex = id.to_string();
        tmp.path("r")
            .join("objects")
            .join(&hex[..2])
            .join(&hex[2..])
    };
    // Damage the tip's object and an ancestor's after storing them through `repo`.
    let middle = versions[1].commit_id();
    for id in [tip, middle] {
        let mut bytes = std::fs::read(object(id)).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(object(id), bytes).unwrap();
    }
    // The handle that stored them returns both from memory, without reading the disk.
    assert_eq!(repo.load(tip).unwrap().commit_id(), tip);
    assert_eq!(repo.load(middle).unwrap().commit_id(), middle);
    // A fresh handle, and the same handle after forget(), read the objects and see the damage.
    for handle in [Repository::open(tmp.path("r")).unwrap(), {
        repo.forget();
        repo
    }] {
        for id in [tip, middle] {
            assert!(
                matches!(handle.load(id), Err(Error::InvalidFormat(ref m)) if m.contains("corrupted")),
                "{id}"
            );
        }
        // Unharmed versions still load.
        let first = versions[0].commit_id();
        assert_eq!(handle.load(first).unwrap().commit_id(), first);
    }
    // A missing object is likewise noticed only by a handle that reads it.
    let fresh = Repository::open(tmp.path("r")).unwrap();
    let root = versions[0].commit_id();
    assert_eq!(fresh.load(root).unwrap().commit_id(), root);
    std::fs::remove_file(object(root)).unwrap();
    assert_eq!(fresh.load(root).unwrap().commit_id(), root);
    assert!(matches!(
        Repository::open(tmp.path("r")).unwrap().load(root),
        Err(Error::CommitNotFound(_))
    ));
}

#[test]
fn head_is_the_clean_workspace_version() {
    let mut g = Graph::directed();
    assert!(g.head().is_none());
    g.add_node("a").unwrap();
    let v1 = g.commit("a");
    let head = g.head().unwrap();
    assert_eq!(head.version_id(), v1.version_id());
    assert_eq!(head.commit_id(), v1.commit_id());
    assert!(head.has_node("a"));
    g.add_node("b").unwrap();
    assert!(g.head().is_none());
    let branched = v1.branch();
    assert_eq!(branched.head().unwrap().version_id(), v1.version_id());
}

fn object_file(repo: &Repository, id: CommitId) -> PathBuf {
    let hex = id.to_string();
    repo.path().join("objects").join(&hex[..2]).join(&hex[2..])
}

fn set_modified(file: &Path, time: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(file).unwrap();
    file.set_modified(time).unwrap();
}

/// Every file below `dir` with its content and time.
fn files(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            out.insert(path.clone(), (std::fs::read(&path).unwrap(), time));
        }
    }
    out
}

/// Collects without a minimum age.
fn collect(repo: &Repository) -> Result<GcReport, Error> {
    repo.gc(&GcOptions::new().with_min_age(Duration::ZERO))
}

/// The commit made on `on` by adding a node named `message`.
fn grow(on: &Snapshot, message: &str) -> Snapshot {
    let mut g = on.branch();
    g.add_node(message).unwrap();
    g.commit(message)
}

/// `main` with two commits, and `trial` with two more on the first of them.
fn main_and_trial(repo: &Repository) -> ([Snapshot; 2], [Snapshot; 2]) {
    let root = Graph::directed().commit("root");
    let main = [root.clone(), grow(&root, "main")];
    repo.publish("main", &main[1], None).unwrap();
    let first = grow(&root, "first");
    let trial = [first.clone(), grow(&first, "second")];
    repo.publish("trial", &trial[1], None).unwrap();
    (main, trial)
}

#[test]
fn garbage_collection_deletes_what_no_ref_reaches() {
    let tmp = TempDir::new("gc");
    let repo = Repository::init(tmp.path("r")).unwrap();
    // Nothing to do in an empty repository.
    assert_eq!(collect(&repo).unwrap(), GcReport::default());
    let (main, trial) = main_and_trial(&repo);
    let [first, second] = trial.each_ref().map(Snapshot::commit_id);
    let all = GcOptions::new().with_min_age(Duration::ZERO);
    let nothing = collect(&repo).unwrap();
    assert_eq!((nothing.reachable, nothing.recent), (4, 0));
    assert_eq!((nothing.removed.len(), nothing.freed_bytes), (0, 0));

    repo.update_ref("trial", None, Some(second)).unwrap();
    // The ref let go of its commits just now.
    let young = repo.gc(&GcOptions::new()).unwrap();
    assert_eq!((young.reachable, young.recent), (2, 2));
    assert!(young.removed.is_empty());
    // Commits can be kept by their IDs, together with their histories.
    let kept = repo.gc(&all.clone().with_keep([second])).unwrap();
    assert_eq!((kept.reachable, kept.removed.len()), (4, 0));
    // A dry run says what would happen, and changes nothing.
    let before = files(repo.path());
    let sizes = [first, second].map(|id| std::fs::metadata(object_file(&repo, id)).unwrap().len());
    let preview = repo.gc(&all.clone().with_dry_run(true)).unwrap();
    let mut removed = vec![first, second];
    removed.sort();
    assert_eq!((preview.reachable, preview.recent), (2, 0));
    assert_eq!((&preview.removed, preview.dry_run), (&removed, true));
    assert_eq!(preview.freed_bytes, sizes.iter().sum::<u64>());
    assert_eq!(files(repo.path()), before);
    let without_second = repo.gc(&all.clone().with_keep([first])).unwrap();
    assert_eq!(without_second.removed, [second]);
    assert_eq!(without_second.freed_bytes, sizes[1]);
    assert!(repo.contains(first) && !repo.contains(second));
    let rest = repo.gc(&all).unwrap();
    assert_eq!((rest.reachable, rest.recent), (2, 0));
    assert_eq!((rest.removed, rest.freed_bytes), (vec![first], sizes[0]));

    // They are gone, for the handle that remembered them, too; everything else is there.
    for repo in [&repo, &Repository::open(repo.path()).unwrap()] {
        for id in [first, second] {
            assert!(!repo.contains(id));
            assert!(matches!(repo.load(id), Err(Error::CommitNotFound(_))));
            assert!(matches!(repo.log(id), Err(Error::CommitNotFound(_))));
        }
        let tip = repo.checkout("main").unwrap();
        assert_eq!(tip.commit_id(), main[1].commit_id());
        assert_eq!(repo.log(tip.commit_id()).unwrap().len(), 2);
    }
    let left: Vec<PathBuf> = files(repo.path()).into_keys().collect();
    let mut expected = vec![
        repo.path().join("CHRONOGRAPH-REPOSITORY"),
        repo.path().join("refs").join("main"),
    ];
    expected.extend(main.iter().map(|s| object_file(&repo, s.commit_id())));
    expected.sort();
    assert_eq!(left, expected);
    // What was deleted can be stored again.
    repo.publish("trial", &trial[1], None).unwrap();
    assert_eq!(repo.log(second).unwrap().len(), 3);
    assert_eq!(collect(&repo).unwrap().reachable, 4);
}

#[test]
fn garbage_collection_goes_by_the_age_of_the_newest_commit() {
    let tmp = TempDir::new("gc-age");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let ([root, _], [first, second]) = main_and_trial(&repo);
    let (first, second) = (first.commit_id(), second.commit_id());
    let snapshot = grow(&root, "lone");
    let lone = repo.store(&snapshot).unwrap();
    repo.update_ref("trial", None, Some(second)).unwrap();
    let hour = Duration::from_secs(3600);
    let hours_ago = |n: u32| SystemTime::now() - n * hour;
    set_modified(&object_file(&repo, first), hours_ago(30));
    set_modified(&object_file(&repo, second), hours_ago(3));
    set_modified(&object_file(&repo, lone), hours_ago(30));
    let older_than = |n: u32, dry: bool| {
        repo.gc(&GcOptions::new().with_min_age(n * hour).with_dry_run(dry))
            .unwrap()
    };
    // The young commit keeps the old one that it builds on, but not the one beside it.
    let preview = older_than(24, true);
    assert_eq!((preview.recent, preview.removed), (2, vec![lone]));
    // Stored again, it is young. Whoever may not change the file, as in a repository that several
    // users share, puts an equal one in its place.
    let file = object_file(&repo, lone);
    if cfg!(unix) {
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&file, permissions).unwrap();
    }
    repo.store(&snapshot).unwrap();
    assert_eq!(older_than(24, true).recent, 3);
    set_modified(&file, hours_ago(30));
    assert_eq!(older_than(24, false).removed, [lone]);
    assert_eq!(older_than(2, true).removed.len(), 2);
    // A time in the future, from a clock that goes ahead, is young unless nothing is.
    set_modified(&object_file(&repo, second), SystemTime::now() + 24 * hour);
    assert_eq!(older_than(2, false).recent, 2);
    let mut removed = vec![first, second];
    removed.sort();
    assert_eq!(older_than(0, false).removed, removed);
}

#[test]
fn garbage_collection_deletes_nothing_when_something_that_stays_is_damaged() {
    let tmp = TempDir::new("gc-damage");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    let ([root, main], [first, second]) = main_and_trial(&repo);
    repo.update_ref("trial", None, Some(second.commit_id()))
        .unwrap();
    let ids = [&root, &main, &first, &second].map(Snapshot::commit_id);
    let file = |id: CommitId| object_file(&repo, id);
    let fails = |options: &GcOptions, what: &str| {
        let before = files(&path);
        for dry in [false, true] {
            let error = repo.gc(&options.clone().with_dry_run(dry)).unwrap_err();
            assert!(error.to_string().contains(what), "{error}");
        }
        assert_eq!(files(&path), before, "{what}");
    };
    let all = GcOptions::new().with_min_age(Duration::ZERO);
    // One bit of the root's content, which the walk along the parents does not look at.
    let whole = std::fs::read(file(ids[0])).unwrap();
    let mut damaged = whole.clone();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(file(ids[0]), damaged).unwrap();
    fails(&all, &format!("{} is corrupted", ids[0]));
    std::fs::remove_file(file(ids[0])).unwrap();
    fails(&all, &ids[0].to_string());
    std::fs::write(file(ids[0]), whole).unwrap();
    // A ref that cannot be read, and refs that are not there at all.
    let refs = path.join("refs");
    std::fs::write(refs.join("other"), "no commit").unwrap();
    fails(&all, "\"other\" is corrupted");
    std::fs::remove_file(refs.join("other")).unwrap();
    std::fs::rename(&refs, path.join("moved")).unwrap();
    fails(&all, "refs");
    std::fs::rename(path.join("moved"), &refs).unwrap();
    // A commit to keep that is not stored.
    let unknown = history(3, 1)[0].commit_id();
    fails(&all.clone().with_keep([unknown]), &unknown.to_string());
    // A damaged commit that would only stay for its age; it can be deleted all the same.
    std::fs::write(file(ids[3]), b"CHRCOMIT").unwrap();
    fails(&GcOptions::new(), &format!("{} is corrupted", ids[3]));
    // Files that are no objects are nobody's business.
    let others = [
        path.join("objects").join("README"),
        file(ids[2]).with_extension("bak"),
    ];
    for other in &others {
        std::fs::write(other, b"x").unwrap();
    }
    let mut removed = ids[2..].to_vec();
    removed.sort();
    assert_eq!(collect(&repo).unwrap().removed, removed);
    assert!(others.iter().all(|other| other.exists()));
    assert_eq!(repo.log(ids[1]).unwrap().len(), 2);
}

#[test]
fn one_garbage_collection_runs_at_a_time() {
    let tmp = TempDir::new("gc-lock");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let repo = repo.with_lock_timeout(Duration::from_millis(50));
    let (_, [_, second]) = main_and_trial(&repo);
    repo.update_ref("trial", None, Some(second.commit_id()))
        .unwrap();
    let lock = repo.path().join("gc.lock");
    std::fs::write(&lock, "12345\n").unwrap();
    match collect(&repo) {
        Err(Error::Locked(path)) => assert_eq!(Path::new(&path), lock),
        other => panic!("{other:?}"),
    }
    // A dry run and the writers do not care.
    let all = GcOptions::new().with_min_age(Duration::ZERO);
    assert_eq!(repo.gc(&all.with_dry_run(true)).unwrap().removed.len(), 2);
    repo.publish("other", &grow(&second, "third"), None)
        .unwrap();
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(collect(&repo).unwrap().reachable, 5);
    assert!(!lock.exists());
}

/// Refs and objects may live in a directory that the repository only links to.
#[test]
fn garbage_collection_sees_what_is_behind_a_link() {
    let link = |to: &Path, at: &Path| {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([at, to])
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    let tmp = TempDir::new("gc-link");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let (_, trial) = main_and_trial(&repo);
    let shared = tmp.path("shared");
    std::fs::create_dir(&shared).unwrap();
    let entry = repo.path().join("refs").join("shared");
    link(&shared, &entry);
    let [first, second] = trial.map(|s| s.commit_id());
    for (name, id) in [("shared/first", first), ("shared/second", second)] {
        repo.update_ref(name, Some(id), None).unwrap();
    }
    repo.update_ref("trial", None, Some(second)).unwrap();
    assert_eq!(files(&shared).len(), 2);
    let names = || -> Vec<String> { repo.refs().unwrap().into_iter().map(|(n, _)| n).collect() };
    assert_eq!(names(), ["main", "shared/first", "shared/second"]);
    let dir = object_file(&repo, second);
    let dir = dir.parent().unwrap();
    std::fs::rename(dir, tmp.path("objects")).unwrap();
    link(&tmp.path("objects"), dir);
    assert_eq!(collect(&repo).unwrap().reachable, 4);
    // The link stays, whatever is deleted behind it.
    for (name, id, left) in [("shared/first", first, 1), ("shared/second", second, 0)] {
        repo.update_ref(name, None, Some(id)).unwrap();
        assert_eq!((files(&shared).len(), names().len()), (left, left + 1));
        assert!(entry.exists());
        let removed = if left == 0 { 2 } else { 0 };
        assert_eq!(collect(&repo).unwrap().removed.len(), removed);
    }
    assert_eq!(files(&tmp.path("objects")).len(), 0);
}

/// Writers, readers and collections without a minimum age, all at once: no update is lost, and no
/// ref ever points at a history that is not there.
#[test]
fn everybody_can_work_during_garbage_collections() {
    let tmp = TempDir::new("gc-stress");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    let rounds = 40;
    let writers = 3;
    /// Stops the loops below, also when a worker fails.
    struct Finish<'a>(&'a AtomicBool);
    impl Drop for Finish<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let done = AtomicBool::new(false);
    let open = || {
        Repository::open(&path)
            .unwrap()
            .with_lock_timeout(Duration::from_secs(60))
    };
    let removed = std::thread::scope(|s| {
        let finish = Finish(&done);
        let collectors: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let repo = open();
                    let mut removed = 0;
                    while !done.load(Ordering::Relaxed) {
                        removed += collect(&repo).unwrap().removed.len();
                    }
                    removed
                })
            })
            .collect();
        let reader = s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                // A fresh handle reads everything from the disk.
                match open().checkout("counter") {
                    Ok(_) | Err(Error::RefNotFound(_)) => {}
                    Err(e) => panic!("{e}"),
                }
            }
        });
        let workers: Vec<_> = (0..writers)
            .map(|worker| {
                let tmp = &tmp;
                s.spawn(move || {
                    let repo = open();
                    let own = format!("own/{worker}");
                    // A repository of its own, and a ref that it copies to the shared one.
                    let mine = Repository::init(tmp.path(&format!("{worker}"))).unwrap();
                    let copied = format!("copied/{worker}");
                    let mut tips: [Option<Snapshot>; 2] = [None, None];
                    for round in 0..rounds {
                        // Everybody counts in one ref ...
                        count(&repo, "counter");
                        // ... and has refs of its own that come and go. Their commits are garbage
                        // in between, and the next ones build on them.
                        let next = [(&own, &tips[0]), (&copied, &tips[1])].map(|(name, tip)| {
                            let message = format!("{name} {round}");
                            match tip {
                                Some(tip) => grow(tip, &message),
                                None => Graph::directed().commit(&message),
                            }
                        });
                        let held = repo.get_ref(&own).unwrap();
                        let published = repo.publish(&own, &next[0], held).unwrap();
                        let held = mine.get_ref(&copied).unwrap();
                        mine.update_ref(&copied, Some(mine.store(&next[1]).unwrap()), held)
                            .unwrap();
                        if round % 8 == 0 {
                            // Another history, which is no fast-forward.
                            let held = repo.get_ref(&copied).unwrap();
                            repo.update_ref(&copied, None, held).unwrap();
                        }
                        if round % 2 == 0 {
                            mine.push(&repo, &copied).unwrap();
                        } else {
                            repo.pull(&mine, &copied).unwrap();
                        }
                        let next = [published, next[1].clone()];
                        for (name, version) in [&own, &copied].into_iter().zip(&next) {
                            let log = repo.log(version.commit_id()).unwrap();
                            assert_eq!(log.len(), version.depth() as usize + 1);
                            if round % 3 != 0 {
                                repo.update_ref(name, None, Some(version.commit_id()))
                                    .unwrap();
                            }
                        }
                        // Now and then they start anew, and nobody needs the old ones again.
                        tips = if round % 8 == 7 {
                            [None, None]
                        } else {
                            next.map(Some)
                        };
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        drop(finish);
        reader.join().unwrap();
        collectors
            .into_iter()
            .map(|c| c.join().unwrap())
            .sum::<usize>()
    });
    let last = collect(&repo).unwrap();
    assert_eq!(last.recent, 0);
    assert!(removed + last.removed.len() > 0);
    let fresh = Repository::open(&path).unwrap();
    assert_eq!(counter(&fresh.checkout("counter").unwrap()), 120);
    let mut reached = 0;
    for (_, id) in fresh.refs().unwrap() {
        fresh.load(id).unwrap();
        reached += fresh.log(id).unwrap().len();
    }
    assert_eq!(reached, last.reachable);
    let objects = files(&path.join("objects"));
    assert_eq!(objects.len(), reached, "{:?}", objects.keys());
}

#[test]
fn a_compacted_ref_keeps_its_content_and_its_last_commits() {
    let tmp = TempDir::new("compact");
    for seed in 0..12 {
        let versions = history(seed, 9);
        let tip = versions.last().unwrap();
        for keep in [0, 1, 4, 7, 8, 100] {
            let repo = Repository::init(tmp.path(&format!("{seed} {keep}"))).unwrap();
            repo.publish("main", tip, None).unwrap();
            // The version from which the kept commits start becomes the root.
            let cut = versions.len() - 1 - keep.min(versions.len() - 1);
            let compacted = repo.compact_ref("main", keep).unwrap();
            let id = compacted.commit_id();
            assert_eq!(repo.get_ref("main").unwrap(), Some(id));
            assert_eq!(id == tip.commit_id(), cut == 0, "IDs stand for histories");
            // Read back from the objects alone.
            let fresh = Repository::open(repo.path()).unwrap();
            let log = fresh.log(id).unwrap();
            assert_eq!(log.len(), versions.len() - cut);
            for (info, version) in log.iter().zip(&versions[cut..]) {
                // Content, message and time.
                let loaded = fresh.load(info.id).unwrap().to_bytes();
                if info.parent.is_some() {
                    assert_eq!(loaded, version.to_bytes());
                } else {
                    assert_eq!(loaded, version.without_history().to_bytes());
                }
            }
            // Only now can the old commits go.
            let report = collect(&repo).unwrap();
            assert_eq!(report.reachable, versions.len() - cut);
            assert_eq!(
                report.removed.len(),
                if cut == 0 { 0 } else { versions.len() }
            );
            // Doing it again changes nothing.
            assert_eq!(repo.compact_ref("main", keep).unwrap().commit_id(), id);
        }
    }
    let repo = Repository::init(tmp.path("none")).unwrap();
    assert!(matches!(
        repo.compact_ref("main", 0),
        Err(Error::RefNotFound(_))
    ));
}

#[test]
fn a_compacted_ref_is_another_history() {
    let tmp = TempDir::new("compact-others");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let ([_, main], [_, second]) = main_and_trial(&repo);
    let merged = merge(&main, &second, "merge").unwrap();
    let old = repo
        .publish("main", &merged, Some(main.commit_id()))
        .unwrap()
        .commit_id();
    let copy = repo.clone_to(tmp.path("copy")).unwrap();
    let compacted = repo.compact_ref("main", 1).unwrap();
    assert_eq!(compacted.message(), "merge");
    assert!(diff(&merged, &compacted).unwrap().is_empty());
    // The other ref keeps the commits it reaches; the old tip is no longer among them.
    let report = collect(&repo).unwrap();
    assert_eq!((report.reachable, report.removed.len()), (2 + 3, 2));
    // Work based on the old history does not get in, neither here nor from a copy.
    let stale = repo.publish("main", &grow(&merged, "stale"), Some(old));
    assert!(matches!(stale, Err(Error::UnrelatedLineage)), "{stale:?}");
    assert!(matches!(
        copy.push(&repo, "main"),
        Err(Error::NotFastForward { .. })
    ));
    assert!(matches!(
        copy.pull(&repo, "main"),
        Err(Error::NotFastForward { .. })
    ));
    copy.update_ref("main", None, Some(old)).unwrap();
    assert_eq!(copy.pull(&repo, "main").unwrap(), compacted.commit_id());
    // Work goes on from the new tip.
    let next = grow(&repo.checkout("main").unwrap(), "next");
    repo.publish("main", &next, Some(compacted.commit_id()))
        .unwrap();
    assert_eq!(repo.log(next.commit_id()).unwrap().len(), 3);
}

/// Compacting is an update like any other: it does not undo what others publish meanwhile.
#[test]
fn compacting_loses_no_concurrent_update() {
    let tmp = TempDir::new("compact-race");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    count(&repo, "main");
    std::thread::scope(|s| {
        let compactor = s.spawn(|| {
            let repo = Repository::open(&path).unwrap();
            for _ in 0..40 {
                let tip = repo.compact_ref("main", 2).unwrap();
                assert!(repo.log(tip.commit_id()).unwrap().len() <= 3);
                collect(&repo).unwrap();
            }
        });
        for _ in 0..3 {
            s.spawn(|| {
                let repo = Repository::open(&path).unwrap();
                for _ in 0..40 {
                    count(&repo, "main");
                }
            });
        }
        compactor.join().unwrap();
    });
    let tip = repo.checkout("main").unwrap();
    assert_eq!(counter(&tip), 121);
    assert!(repo.compact_ref("main", 0).unwrap().depth() == 0);
}
