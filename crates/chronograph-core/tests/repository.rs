//! Durable repositories: content-addressed commit IDs, store and load across handles,
//! compare-and-swap refs under contention, corruption detection, replication and the histories of
//! merges.

mod common;
#[path = "common/packs.rs"]
mod packs;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chronograph_core::{
    CommitId, Error, GcOptions, GcReport, Graph, MergeOptions, Nodes, PackOptions, PackReport,
    Remote, RemoteRepository, Repository, RepositoryServer, Resolution, Snapshot, Times, Value,
    VerifyReport, VersionId, common_ancestor, diff, merge, merge_at, merge_with, rebase,
    rebase_with, revert,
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

/// Writers with clocks of their own, who begin at an older tip as often as not, publish one to four
/// commits, some of them merges. A second repository gets the same without times.
#[test]
fn times_of_several_writers_can_move() {
    let tmp = TempDir::new("times");
    let (mut moved, mut kept, mut refused) = (0, 0, 0);
    for seed in 0..12 {
        let mut rng = Rng::new(seed);
        let paths = [tmp.path(&format!("t{seed}")), tmp.path(&format!("p{seed}"))];
        for path in &paths {
            let repo = Repository::init(path).unwrap();
            let mut g = Graph::directed();
            g.add_nodes(["a", "b", "c", "d"]).unwrap();
            repo.publish("main", &g.commit("start"), None).unwrap();
        }
        let handles = || paths.each_ref().map(|p| Repository::open(p).unwrap());
        // Each writer: its handles, what it has seen last and how far its clock is off.
        let mut writers: Vec<_> = (0..4)
            .map(|_| {
                let repos = handles();
                let at = repos.each_ref().map(|r| r.checkout("main").unwrap());
                (repos, at, rng.below(60))
            })
            .collect();
        // What each commit asked for, by its message.
        let mut asked: BTreeMap<String, i64> = BTreeMap::new();
        for round in 0..30 {
            let (repos, at, off) = &mut writers[rng.below(4) as usize];
            if rng.below(2) == 0 {
                *at = repos.each_ref().map(|r| r.checkout("main").unwrap());
            }
            let mut tips = at.clone();
            let mut time = tips[0].timeline().iter().filter_map(|e| e.1).next_back();
            for k in 0..1 + rng.below(4) {
                let now = (10 * round + *off + rng.below(8)) as i64;
                let now = time.map_or(now, |t| t.max(now));
                time = Some(now);
                let message = format!("{round}-{k}");
                asked.insert(message.clone(), now);
                let (u, v) = (
                    *rng.pick(&["a", "b", "c", "d"]),
                    *rng.pick(&["a", "b", "c"]),
                );
                let (weight, joins) = (rng.below(9), rng.below(4) == 0);
                for (tip, timestamp) in tips.iter_mut().zip([Some(now), None]) {
                    let mut w = tip.branch();
                    if joins {
                        w.add_node(&message).unwrap();
                        let side = w.commit("side");
                        *tip =
                            merge_with(tip, &side, &message, timestamp, Nodes::Explicit).unwrap();
                        continue;
                    }
                    if w.has_edge(u, v) {
                        w.set_weight(u, v, weight).unwrap();
                    } else {
                        w.add_edge(u, v, weight).unwrap();
                    }
                    *tip = match timestamp {
                        Some(t) => w.commit_at(&message, t).unwrap(),
                        None => w.commit(&message),
                    };
                }
            }
            let options = || MergeOptions::new().with_resolution(Resolution::Theirs);
            let base = at[0].commit_id();

            // Without the option it fails exactly if one of the commits would go back.
            let before = repos[0].checkout("main").unwrap();
            let own = tips[0].timeline().split_off(at[0].timeline().len());
            let mut latest = before.timeline().iter().filter_map(|e| e.1).next_back();
            let late = own.iter().find(|(_, t, _)| {
                let late = latest > *t;
                latest = latest.max(*t);
                late
            });
            let strict = rebase_with(&tips[0], &before, options());
            match late {
                None => assert!(strict.is_ok()),
                Some((id, t, _)) => {
                    refused += 1;
                    let Err(Error::TimeOrder {
                        version,
                        timestamp,
                        parent,
                    }) = strict
                    else {
                        panic!("seed {seed}, round {round}: {strict:?}")
                    };
                    assert_eq!((version, Some(timestamp)), (Some(id.to_string()), *t));
                    assert!(parent > timestamp);
                    let published = repos[0].publish_with("main", &tips[0], Some(base), options());
                    assert!(
                        matches!(published, Err(Error::TimeOrder { version: Some(v), .. })
                        if v == id.to_string())
                    );
                    assert_eq!(repos[0].get_ref("main").unwrap(), Some(before.commit_id()));
                }
            }

            let moving = options().with_times(Times::Move);
            let timed = repos[0].publish_with("main", &tips[0], Some(base), moving);
            let plain = repos[1].publish_with("main", &tips[1], Some(at[1].commit_id()), options());
            *at = [timed.unwrap(), plain.unwrap()];
            assert_eq!(at[0].content_digest(), at[1].content_digest());
        }

        let [timed, plain] = handles().map(|r| {
            assert!(r.verify(None).unwrap().is_ok());
            r.checkout("main").unwrap()
        });
        assert_eq!(timed.content_digest(), plain.content_digest());
        let line = timed.timeline();
        let messages = line.iter().map(|e| e.2);
        assert!(messages.eq(plain.timeline().iter().map(|e| e.2)));
        let mut latest = i64::MIN;
        for (_, time, message) in &line[1..] {
            let (time, asked) = (time.unwrap(), asked[&**message]);
            assert_eq!(time, asked.max(latest), "seed {seed}, commit {message}");
            *(if time == asked { &mut kept } else { &mut moved }) += 1;
            latest = time;
        }
        for t in 0..latest + 2 {
            let newest = line.iter().rfind(|e| e.1.is_none_or(|time| time <= t));
            let found = timed.as_of(t).map(|s| s.version_id());
            assert_eq!(found, newest.map(|e| e.0));
        }
    }
    assert!(
        moved > 30 && kept > 30 && refused > 30,
        "{moved} {kept} {refused}"
    );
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
fn a_limited_log_checks_only_the_commits_it_lists() {
    let tmp = TempDir::new("limited-log");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let versions = history(11, 5);
    let tip = repo.store(&versions[4]).unwrap();
    let mut expected = repo.log(tip).unwrap();
    expected.reverse();
    packs::set_bytes(repo.path(), versions[2].commit_id(), b"broken");
    assert_eq!(repo.log_limited(tip, 2).unwrap(), expected[..2]);
    assert!(matches!(
        repo.log_limited(tip, 3),
        Err(Error::InvalidFormat(_))
    ));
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
        let hex = v.commit_id();
        let original = object(&repo, hex);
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
            packs::set_bytes(repo.path(), hex, &bytes);
            let fresh = Repository::open(tmp.path("r")).unwrap();
            assert!(
                matches!(fresh.load(id), Err(Error::InvalidFormat(ref m)) if m.contains("corrupted")),
                "damage to {hex} went unnoticed"
            );
        }
        packs::set_bytes(repo.path(), hex, &original);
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

/// Before anything is created, the refs of the source are read.
#[test]
fn a_clone_of_unreadable_refs_leaves_nothing() {
    let tmp = TempDir::new("clone-refs");
    let repo = Repository::init(tmp.path("r")).unwrap();
    repo.publish("main", &Graph::directed().commit("root"), None)
        .unwrap();
    std::fs::write(repo.path().join("refs").join("bad"), "no commit").unwrap();
    let to = tmp.path("copy");
    for copied in [repo.clone_to(&to), Repository::clone_from(&repo, &to)] {
        assert!(matches!(copied, Err(Error::InvalidFormat(_))), "{copied:?}");
        assert!(!to.exists());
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

/// Creates directory `dir`, in which file names tell case apart if they can.
fn tell_case_apart(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    if cfg!(windows) {
        // An empty directory of NTFS can be told to.
        let _ = std::process::Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(dir)
            .arg("enable")
            .output();
    }
}

/// Where a file system tells case apart, earlier versions could create refs whose names differ only in
/// case: they stay separate refs that can be read, moved and deleted.
#[test]
fn refs_that_differ_only_in_case_stay_usable_where_they_exist() {
    let tmp = TempDir::new("both-cases");
    let refs = tmp.path("r").join("refs");
    tell_case_apart(&refs);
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

/// How two names stand to each other.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Relation {
    /// Both can be refs.
    Apart,
    Same,
    /// The first part in which they differ, and it differs in case only.
    Spelling(usize),
    /// The first one is a directory of the second one.
    Above,
    /// The second one is a directory of the first one.
    Below,
}

fn relation(name: &str, other: &str) -> Relation {
    let [a, b] = [name, other].map(|name| name.split('/').collect::<Vec<_>>());
    for (i, (a, b)) in a.iter().zip(&b).enumerate() {
        if !a.eq_ignore_ascii_case(b) {
            return Relation::Apart;
        }
        if a != b {
            return Relation::Spelling(i);
        }
    }
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Less => Relation::Above,
        std::cmp::Ordering::Equal => Relation::Same,
        std::cmp::Ordering::Greater => Relation::Below,
    }
}

/// What there is of another ref while somebody works on one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum There {
    Ref,
    /// Its lock file: somebody holds it, or a crash has left it behind.
    Lock,
    /// Its lock file and the temporary file of the writer.
    Writer,
    /// The ref and its lock file.
    Moving,
    /// The temporary file alone.
    Temporary,
    /// An empty directory of its name.
    Directory,
    /// Its lock file for a moment: the ref has been deleted, or its writer gives up.
    Leaving,
    /// Its lock file and the temporary file, which becomes the ref in a moment.
    Coming,
}

type Operation = (&'static str, fn(&Bench, &str) -> Result<(), Error>);

/// Point a ref at the third version, whether or not it exists.
const PLACE: [Operation; 4] = [
    ("update", |b, name| {
        let next = |_: Option<&Snapshot>| Ok::<_, Error>(b.versions[2].clone());
        b.repo.update(name, next).map(drop)
    }),
    ("push over HTTP", |b, name| {
        b.source.push(&b.remote, name).map(drop)
    }),
    ("pull", |b, name| b.repo.pull(&b.source, name).map(drop)),
    ("clone", |b, _| b.repo.copy_refs_from(&b.source)),
];
/// Need that it does not exist.
const CREATE: [Operation; 2] = [
    ("create", |b, name| {
        b.repo.update_ref(name, Some(b.id(2)), None)
    }),
    ("publish", |b, name| {
        b.repo.publish(name, &b.versions[2], None).map(drop)
    }),
];
/// Need that it points at the second version.
const CHANGE: [Operation; 4] = [
    ("move", |b, name| {
        b.repo.update_ref(name, Some(b.id(2)), Some(b.id(1)))
    }),
    ("delete", |b, name| {
        b.repo.update_ref(name, None, Some(b.id(1)))
    }),
    ("publish again", |b, name| {
        let base = Some(b.id(1));
        b.repo.publish(name, &b.versions[2], base).map(drop)
    }),
    ("compact_ref", |b, name| {
        b.repo.compact_ref(name, 0).map(drop)
    }),
];
const OTHER: [Operation; 2] = [
    ("delete nothing", |b, name| {
        b.repo.update_ref(name, None, None)
    }),
    ("gc", |b, _| b.repo.gc(&GcOptions::new()).map(drop)),
];

/// What must come of `operation` on ref `name`, which exists if it is `held`, beside what is
/// `there` of `other`. File names that differ only in case are the same if the file system `folds`.
fn expected(
    (operation, name, held): (&str, &str, bool),
    (other, there): (&str, There),
    folds: bool,
) -> String {
    use There::*;
    let relation = relation(name, other);
    let is_new = !held && (PLACE.iter().chain(&CREATE)).any(|(new, _)| *new == operation);
    if is_new && !matches!(relation, Relation::Same | Relation::Apart) {
        // The two cannot both exist. Whoever may be about to create the other one is waited for.
        // The directories that hold its files must go, unless they hold `name`, too.
        let in_the_way = match relation {
            Relation::Spelling(i) => i + 1 < other.split('/').count(),
            _ => relation == Relation::Above,
        };
        return match there {
            Lock | Writer => format!("locked by {other}.lock"),
            Directory | Leaving => "done".into(),
            Temporary if !in_the_way => "done".into(),
            Temporary => format!("no {name} while {:?} exists", temporary(other)),
            Ref | Moving | Coming => match relation {
                Relation::Spelling(i) => {
                    let parts: Vec<&str> = other.split('/').take(i + 1).collect();
                    format!("no {name}: {:?} exists", parts.join("/"))
                }
                Relation::Above => format!("no {name} while refs nested below it exist"),
                _ => format!("no {name} while ref {other:?} exists"),
            },
        };
    }
    // Only the ref itself matters.
    let one_lock = name == other || folds && name.eq_ignore_ascii_case(other);
    match operation {
        "gc" => "done".into(),
        "compact_ref" if !held => "not found".into(),
        _ if one_lock && matches!(there, Lock | Writer | Moving) => {
            format!("locked by {name}.lock")
        }
        "delete nothing" if held => "conflict".into(),
        "delete nothing" => "done".into(),
        _ if CHANGE.iter().any(|(change, _)| *change == operation) && !held => "conflict".into(),
        _ => "done".into(),
    }
}

/// The temporary file of the writer of ref `name`.
fn temporary(name: &str) -> String {
    match name.rsplit_once('/') {
        Some((above, base)) => format!("{above}/.{base}.1.2.3.tmp"),
        None => format!(".{name}.1.2.3.tmp"),
    }
}

/// An outcome in the words of [`expected`].
fn in_words(result: Result<(), Error>) -> String {
    let words = |why: &str| {
        let why = why
            .strip_prefix("ref \"")
            .and_then(|why| why.split_once('"'));
        let (name, why) = why.unwrap_or(("?", ""));
        let why = why.replace(" cannot be created", "");
        let why = why.split([',', '(']).next().unwrap().trim_end();
        format!("no {name}{why}")
    };
    match result {
        Ok(()) => "done".into(),
        Err(Error::Locked(lock)) => {
            let lock = lock.replace('\\', "/");
            let lock = lock.rsplit_once("refs/").map_or("?", |(_, lock)| lock);
            format!("locked by {}", lock.split(' ').next().unwrap())
        }
        Err(Error::InvalidArgument(why)) => words(&why),
        Err(Error::Io { message, .. }) if message.starts_with("ref \"") => words(&message),
        Err(Error::RefConflict { .. }) => "conflict".into(),
        Err(Error::RefNotFound(_)) => "not found".into(),
        Err(e) => format!("{e:?}"),
    }
}

/// A repository, another one whose refs are copied, and the first one over HTTP. Both have three
/// versions of one history.
struct Bench {
    repo: Repository,
    source: Repository,
    server: Option<RepositoryServer>,
    remote: RemoteRepository,
    versions: Vec<Snapshot>,
}

impl Bench {
    fn new(dir: &Path, versions: &[Snapshot], lock_timeout: Duration) -> Bench {
        let open = |name: &str| {
            let repo = Repository::init(dir.join(name)).unwrap();
            repo.store(&versions[2]).unwrap();
            repo.with_lock_timeout(lock_timeout)
        };
        let server = RepositoryServer::start(open("r"), "127.0.0.1:0", None).unwrap();
        Bench {
            repo: open("r"),
            source: open("source"),
            remote: RemoteRepository::new(&server.url()).unwrap(),
            server: Some(server),
            versions: versions.to_vec(),
        }
    }

    fn id(&self, version: usize) -> CommitId {
        self.versions[version].commit_id()
    }

    /// Runs `operation` on ref `name`, which exists if it is `held`, beside what is `there` of
    /// `other`, and compares the outcome, the refs and the files with what is expected. `None` if
    /// there can be no such situation, or if it tells nothing.
    fn run(
        &self,
        (operation, run): Operation,
        (name, held): (&str, bool),
        (other, there): (&str, There),
        folds: bool,
    ) -> Option<Result<(), String>> {
        use There::*;
        let waits = matches!(there, Leaving | Coming);
        let impossible = match relation(name, other) {
            Relation::Same => matches!(there, Ref | Moving | Coming),
            // Here it is enough to see that nothing happens.
            Relation::Apart => waits || !["create", "move", "delete"].contains(&operation),
            _ => there == Coming && held,
        };
        if impossible || waits && operation == "gc" {
            return None;
        }
        let refs = self.repo.path().join("refs");
        let copied = self.source.path().join("refs");
        for dir in [&refs, &copied] {
            for (path, is_file) in tree(dir).into_iter().rev() {
                let path = below(dir, &path);
                match is_file {
                    true => std::fs::remove_file(path).unwrap(),
                    false => std::fs::remove_dir(path).unwrap(),
                }
            }
        }
        let write = |path: &Path, version: usize| {
            std::fs::create_dir_all(path.parent().unwrap())?;
            let mut file = std::fs::File::create_new(path)?;
            std::io::Write::write_all(&mut file, format!("{}\n", self.id(version)).as_bytes())
        };
        write(&below(&copied, name), 2).unwrap();
        if held {
            write(&below(&refs, name), 1).unwrap();
        }
        let its_ref = below(&refs, other);
        let its_lock = below(&refs, &format!("{other}.lock"));
        let its_file = below(&refs, &temporary(other));
        let made = match there {
            Ref => write(&its_ref, 0),
            Lock | Leaving => write(&its_lock, 0),
            Writer | Coming => write(&its_lock, 0).and_then(|()| write(&its_file, 0)),
            Moving => write(&its_lock, 0).and_then(|()| write(&its_ref, 0)),
            Temporary => write(&its_file, 0),
            Directory => std::fs::create_dir_all(its_ref.parent().unwrap())
                .and_then(|()| std::fs::create_dir(&its_ref)),
        };
        let before = tree(&refs);
        // Two refs that exclude each other cannot exist where file names ignore case.
        if made.is_err() || matches!(there, Ref | Moving) && !before.contains_key(other) {
            return None;
        }

        let result = std::thread::scope(|s| {
            if waits {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(1));
                    let begun = std::time::Instant::now();
                    while there == Coming && std::fs::rename(&its_file, &its_ref).is_err() {
                        assert!(begun.elapsed() < Duration::from_secs(5), "{name}, {other}");
                    }
                    std::fs::remove_file(&its_lock).unwrap();
                    let mut dir = its_lock.parent().unwrap();
                    while dir != refs && std::fs::remove_dir(dir).is_ok() {
                        dir = dir.parent().unwrap();
                    }
                });
            }
            run(self, name)
        });

        let expected = expected((operation, name, held), (other, there), folds);
        let seen = in_words(result);
        let mut left = BTreeMap::new();
        if matches!(there, Ref | Moving | Coming) {
            left.insert(other.to_string(), self.id(0));
        }
        match (expected == "done", operation) {
            (true, "delete") => {}
            (true, "compact_ref") => {
                let root = self.versions[1].without_history();
                left.insert(name.to_string(), root.commit_id());
            }
            (true, _) if !OTHER.iter().any(|(other, _)| *other == operation) => {
                left.insert(name.to_string(), self.id(2));
            }
            _ if held => {
                left.insert(name.to_string(), self.id(1));
            }
            _ => {}
        }
        let mut files: BTreeSet<String> = left.keys().cloned().collect();
        let gone = |path: &str| {
            path.ends_with(".tmp") && (operation == "gc" || there == Coming)
                || path.ends_with(".lock") && waits
        };
        for (path, is_file) in &before {
            if *is_file && (path.contains(".lock") || path.contains(".tmp")) && !gone(path) {
                files.insert(path.clone());
            }
        }
        let after = tree(&refs);
        let found = after.iter().filter(|(_, is_file)| **is_file);
        let found: BTreeSet<String> = found.map(|(path, _)| path.clone()).collect();
        // A directory is there for what it holds, or somebody else has left it.
        let idle = after.iter().find(|(dir, is_file)| {
            let holds = |path: &String| path.starts_with(&format!("{dir}/"));
            !**is_file && !after.keys().any(holds) && !before.contains_key(*dir)
        });
        let refs: Result<BTreeMap<_, _>, _> = self.repo.refs().map(|r| r.into_iter().collect());
        let wrong = if seen != expected {
            format!("{seen}, not {expected}")
        } else if refs.as_ref().ok() != Some(&left) {
            format!("{seen}, but the refs are {refs:?}")
        } else if found != files {
            format!("{seen}, but the files are {found:?}")
        } else if let Some((dir, _)) = idle {
            format!("{seen}, but {dir} is left")
        } else {
            return Some(Ok(()));
        };
        let held = if held { "" } else { "new " };
        let cell = format!("{operation}, {held}{name} beside {there:?} {other}");
        Some(Err(format!("{cell}: {wrong}")))
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.server.take().unwrap().stop();
    }
}

/// The path of what is called `name` below `dir`.
fn below(dir: &Path, name: &str) -> PathBuf {
    let mut path = dir.to_path_buf();
    path.extend(name.split('/'));
    path
}

/// The files (`true`) and directories below `dir`, directories before what they hold.
fn tree(dir: &Path) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![(dir.to_path_buf(), String::new())];
    while let Some((dir, above)) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{above}{}", entry.file_name().to_string_lossy());
            let is_dir = entry.file_type().unwrap().is_dir();
            if is_dir {
                dirs.push((entry.path(), format!("{name}/")));
            }
            out.insert(name, !is_dir);
        }
    }
    out
}

/// Names that exclude each other in every way, and some that do not.
const NAMES: [&str; 8] = ["a", "A", "a/b", "A/b", "a/B", "a/c", "a/b/c", "a.b"];

/// Everything that one can do with a ref, beside everything that there can be of another one. What
/// must come of it follows from the two names (see [`expected`]).
#[test]
fn refs_beside_everything_that_there_can_be_of_another() {
    use There::*;
    let mut g = Graph::directed();
    let versions = ["0", "1", "2"].map(|name| {
        g.add_node(name).unwrap();
        g.commit(name)
    });
    let run = |i: usize| {
        let (name, tmp) = (NAMES[i], TempDir::new(&format!("beside-{i}")));
        let refs = tmp.path("r").join("refs");
        if i % 2 == 1 {
            tell_case_apart(&refs);
        }
        let hasty = Bench::new(&tmp.0, &versions, Duration::ZERO);
        let patient = Bench::new(&tmp.0, &versions, Duration::from_secs(20));
        std::fs::write(refs.join("probe"), "").unwrap();
        let folds = refs.join("PROBE").exists();
        let (mut cells, mut wrong) = (0, Vec::new());
        for other in NAMES {
            for there in [
                Ref, Lock, Writer, Moving, Temporary, Directory, Leaving, Coming,
            ] {
                let bench = if matches!(there, Leaving | Coming) {
                    &patient
                } else {
                    &hasty
                };
                for held in [false, true] {
                    let new = if held { &[][..] } else { &CREATE };
                    for &operation in PLACE.iter().chain(new).chain(&CHANGE).chain(&OTHER) {
                        let done = bench.run(operation, (name, held), (other, there), folds);
                        cells += usize::from(done.is_some());
                        wrong.extend(done.and_then(Result::err));
                    }
                }
            }
        }
        (cells, wrong)
    };
    let (mut cells, mut wrong) = (0, Vec::new());
    std::thread::scope(|s| {
        let threads = std::array::from_fn::<_, { NAMES.len() }, _>(|i| s.spawn(move || run(i)));
        for thread in threads {
            let (more, bad) = thread.join().unwrap();
            cells += more;
            wrong.extend(bad);
        }
    });
    assert!(
        wrong.is_empty(),
        "{} of {cells}:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(cells > 5000, "{cells}");
}

/// Of all that keeps a ref from being created, the strongest is the reason, whatever a directory lists
/// first: a ref, then a lock, then what else a crash has left.
#[test]
fn a_new_ref_is_refused_for_the_strongest_reason() {
    let tmp = TempDir::new("reasons");
    let refs = tmp.path("r").join("refs");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let repo = repo.with_lock_timeout(Duration::ZERO);
    let id = repo.store(&history(24, 1)[0]).unwrap();
    let create = || in_words(repo.update_ref("a", Some(id), None));
    let there = [
        ("a/c/x", "no a while refs nested below it exist"),
        ("a/z", "no a while refs nested below it exist"),
        ("a/c.lock", "locked by a/c.lock"),
        ("a/d/x.lock", "locked by a/d/x.lock"),
        ("a/.z.1.tmp", "no a while \"a/.z.1.tmp\" exists"),
        ("a/c/.x.1.tmp", "no a while \"a/c/.x.1.tmp\" exists"),
    ];
    for (name, _) in there {
        std::fs::create_dir_all(below(&refs, name).parent().unwrap()).unwrap();
        std::fs::write(below(&refs, name), format!("{id}\n")).unwrap();
    }
    for (name, why) in there {
        assert_eq!(create(), why);
        std::fs::remove_file(below(&refs, name)).unwrap();
    }
    assert_eq!(create(), "done");
}

/// Two writers that create refs that exclude each other at the same moment, and delete them again:
/// there is never more than one of the two, and whoever is refused is told why.
#[test]
fn refs_that_exclude_each_other_are_created_one_at_a_time() {
    let mut pairs = Vec::new();
    for (i, one) in NAMES.into_iter().enumerate() {
        for other in &NAMES[i + 1..] {
            if relation(one, other) != Relation::Apart {
                pairs.push([one, other]);
            }
        }
    }
    let race = |(i, [one, other]): (usize, [&str; 2])| {
        let tmp = TempDir::new(&format!("exclude-{i}"));
        if i % 2 == 1 {
            tell_case_apart(&tmp.path("r").join("refs"));
        }
        let repo = Repository::init(tmp.path("r")).unwrap();
        let id = repo.store(&history(23, 1)[0]).unwrap();
        for round in 0..30 {
            let barrier = std::sync::Barrier::new(2);
            let write = |name: &str, other: &str| {
                barrier.wait();
                let created = repo.update_ref(name, Some(id), None);
                let is_there = created.is_ok();
                if is_there {
                    assert_eq!(repo.refs().unwrap(), [(name.to_string(), id)]);
                    repo.update_ref(name, None, Some(id)).unwrap();
                } else {
                    let why = expected(("create", name, false), (other, There::Ref), false);
                    assert_eq!(in_words(created), why);
                }
                is_there
            };
            let created = std::thread::scope(|s| {
                let first = s.spawn(|| write(one, other));
                let second = write(other, one);
                first.join().unwrap() || second
            });
            assert!(created, "{one}, {other}, {round}");
        }
        assert_eq!(repo.refs().unwrap(), []);
        assert!(
            tree(&tmp.path("r").join("refs")).is_empty(),
            "{one}, {other}"
        );
    };
    std::thread::scope(|s| {
        for part in 0..4 {
            let pairs = pairs.iter().copied().enumerate();
            let race = &race;
            s.spawn(move || pairs.filter(|(i, _)| i % 4 == part).for_each(race));
        }
    });
}

/// A link is spelled as it is here, whatever the directory is called that it leads to.
#[test]
fn names_behind_a_link_are_exact() {
    let tmp = TempDir::new("case-link");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let id = repo.store(&history(20, 1)[0]).unwrap();
    std::fs::create_dir(tmp.path("team")).unwrap();
    link(&tmp.path("team"), &repo.path().join("refs").join("Team"));
    repo.update_ref("Team/x", Some(id), None).unwrap();
    assert_eq!(repo.refs().unwrap(), [("Team/x".to_string(), id)]);
    for name in ["Team/x", "team/x", "Team/X", "TEAM/X"] {
        let held = (name == "Team/x").then_some(id);
        assert_eq!(repo.get_ref(name).unwrap(), held, "{name}");
    }
    // The link stays, empty or not, and keeps others from its name.
    let refused = |name: &str| in_words(repo.update_ref(name, Some(id), None));
    assert_eq!(refused("Team"), "no Team while refs nested below it exist");
    assert_eq!(refused("team/y"), "no team/y: \"Team\" exists");
    repo.update_ref("Team/x", None, Some(id)).unwrap();
    assert_eq!(refused("Team"), "no Team while \"Team\" exists");
    assert_eq!(refused("TEAM"), "no TEAM while \"Team\" exists");
    repo.update_ref("Team/x", Some(id), None).unwrap();
    // It may lead nowhere, for a while.
    std::fs::rename(tmp.path("team"), tmp.path("away")).unwrap();
    assert_eq!(refused("Team/z"), "no Team/z while \"Team\" exists");
    std::fs::rename(tmp.path("away"), tmp.path("team")).unwrap();
    assert_eq!(repo.refs().unwrap(), [("Team/x".to_string(), id)]);
}

/// Where the file system ignores case, a file opens under every spelling of its name, and it can be
/// gone when somebody asks how it is spelled.
#[test]
fn names_are_exact_while_refs_come_and_go() {
    let tmp = TempDir::new("case-race");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let ids = [&history(21, 1)[0], &history(22, 1)[0]].map(|s| repo.store(s).unwrap());
    let names = ["main", "MAIN"];
    let done = AtomicBool::new(false);
    let watch = |look: &dyn Fn()| {
        while !done.load(Ordering::Relaxed) {
            look();
        }
    };
    let (repo, watch) = (&repo, &watch);
    std::thread::scope(|s| {
        let finish = Finish(&done);
        for (name, id) in names.into_iter().zip(ids) {
            s.spawn(move || {
                watch(&|| {
                    let found = repo.get_ref(name).unwrap();
                    assert!(found.is_none_or(|found| found == id), "{name}: {found:?}");
                    match repo.checkout(name) {
                        Ok(version) => assert_eq!(version.commit_id(), id, "{name}"),
                        Err(Error::RefNotFound(_)) => {}
                        Err(e) => panic!("{name}: {e}"),
                    }
                });
            });
        }
        s.spawn(move || {
            watch(&|| {
                for (name, id) in repo.refs().unwrap() {
                    let one = names.iter().position(|n| *n == name);
                    assert_eq!(id, one.map_or(id, |one| ids[one]), "{name}");
                }
            });
        });
        // The lock file of `foo` is no ref either.
        s.spawn(move || watch(&|| assert_eq!(repo.get_ref("foo.LOCK").unwrap(), None)));
        for _ in 0..60 {
            for (name, id) in names.into_iter().zip(ids) {
                repo.update_ref(name, Some(id), None).unwrap();
                count(repo, "foo");
                repo.update_ref(name, None, Some(id)).unwrap();
            }
        }
        drop(finish);
    });
}

#[test]
fn parent_and_nested_refs_race_without_spurious_failures() {
    let tmp = TempDir::new("nested-race");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    let a = repo.store(&history(10, 1)[0]).unwrap();
    let rounds = 150;
    let workers: Vec<_> = ["p", "p/c", "p/d/e", "q/c/e", "q/d/e"]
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
                        // The parent or a nested ref exists at that moment, and the message says so.
                        // Nothing is in the way of the others, whichever directories are removed
                        // with a last ref.
                        Err(Error::Io { message, .. })
                            if name.starts_with('p') && message.contains("cannot be created") => {}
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
    // Damage the tip's object and an ancestor's after storing them through `repo`.
    let middle = versions[1].commit_id();
    for id in [tip, middle] {
        let mut bytes = object(&repo, id);
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        packs::set_bytes(repo.path(), id, &bytes);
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
    packs::remove(&tmp.path("r"), root);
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
    packs::object_file(repo.path(), id)
}

/// The bytes of an object, wherever they are.
fn object(repo: &Repository, id: CommitId) -> Vec<u8> {
    packs::object(repo.path(), id).unwrap()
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
    let sizes = [first, second].map(|id| object(&repo, id).len() as u64);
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
    let mut left: Vec<PathBuf> = files(repo.path()).into_keys().collect();
    let mut expected = vec![
        repo.path().join("CHRONOGRAPH-REPOSITORY"),
        repo.path().join("refs").join("main"),
    ];
    if packs::packs(repo.path()).is_empty() {
        expected.extend(main.iter().map(|s| object_file(&repo, s.commit_id())));
    } else {
        assert_eq!(
            stored(&repo),
            main.iter().map(Snapshot::commit_id).collect()
        );
        left.retain(|file| !file.starts_with(repo.path().join("packs")));
    }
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
    packs::set_time(repo.path(), first, hours_ago(30));
    packs::set_time(repo.path(), second, hours_ago(3));
    packs::set_time(repo.path(), lone, hours_ago(30));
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
    if cfg!(unix) && file.exists() {
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&file, permissions).unwrap();
    }
    repo.store(&snapshot).unwrap();
    assert_eq!(older_than(24, true).recent, 3);
    packs::set_time(repo.path(), lone, hours_ago(30));
    assert_eq!(older_than(24, false).removed, [lone]);
    assert_eq!(older_than(2, true).removed.len(), 2);
    // A time in the future, from a clock that goes ahead, is young unless nothing is.
    packs::set_time(repo.path(), second, SystemTime::now() + 24 * hour);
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
    let whole = object(&repo, ids[0]);
    let mut damaged = whole.clone();
    *damaged.last_mut().unwrap() ^= 1;
    packs::set_bytes(&path, ids[0], &damaged);
    fails(&all, &format!("{} is corrupted", ids[0]));
    packs::remove(&path, ids[0]);
    fails(&all, &ids[0].to_string());
    std::fs::write(object_file(&repo, ids[0]), whole).unwrap();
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
    packs::set_bytes(&path, ids[3], b"CHRCOMIT");
    fails(&GcOptions::new(), &format!("{} is corrupted", ids[3]));
    // Files that are no objects are nobody's business.
    let others = [
        path.join("objects").join("README"),
        object_file(&repo, ids[2]).with_extension("bak"),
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

/// Makes `at` a link to directory `to`.
fn link(to: &Path, at: &Path) {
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
}

/// Refs and objects may live in a directory that the repository only links to.
#[test]
fn garbage_collection_sees_what_is_behind_a_link() {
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

/// Stops threads that go on until others are done, also when one of these fails.
struct Finish<'a>(&'a AtomicBool);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// How long whoever collects or packs again and again leaves the lock to others. Who waits for it looks every 20 ms:
/// without a pause, one of two would keep the other out.
const PAUSE: Duration = Duration::from_millis(30);

/// Writers, readers and collections without a minimum age, all at once: no update is lost, and no
/// ref ever points at a history that is not there.
#[test]
fn everybody_can_work_during_garbage_collections() {
    let tmp = TempDir::new("gc-stress");
    let path = tmp.path("r");
    let repo = Repository::init(&path).unwrap();
    let rounds = 40;
    let writers = 3;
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
                        std::thread::sleep(PAUSE);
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
                        let mut held = repo.get_ref(&own).unwrap();
                        if tips[0].is_none() {
                            // Another history, which does not replace what is there by itself.
                            repo.update_ref(&own, None, held.take()).unwrap();
                        }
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
    assert_eq!(stored(&repo).len(), reached);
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

/// The commit of a root is its content, message and time. If the new root has those of the old one,
/// they are one commit, and the two histories belong together.
#[test]
fn a_compacted_ref_can_begin_like_the_old_history() {
    let tmp = TempDir::new("compact-same");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let root = Graph::directed().commit("nothing yet");
    let mut taken_back = grow(&root, "x").branch();
    taken_back.remove_node("x").unwrap();
    let old = taken_back.commit("nothing yet");
    repo.publish("main", &old, None).unwrap();
    let compacted = repo.compact_ref("main", 0).unwrap();
    assert_eq!(compacted.commit_id(), root.commit_id());
    let late = repo.publish("main", &grow(&old, "y"), Some(old.commit_id()));
    let late = late.unwrap();
    assert!(late.has_node("y"));
    assert_eq!(repo.log(late.commit_id()).unwrap().len(), 2);
}

/// What was published is replaced by another history only on purpose, whether or not somebody else
/// was faster.
#[test]
fn a_publish_never_replaces_another_history() {
    let tmp = TempDir::new("publish-other");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let ([root, main], _) = main_and_trial(&repo);
    let other = Graph::undirected().commit("other");
    let cut = grow(&main, "grown").without_history();
    let tip = Some(main.commit_id());
    for base in [main.commit_id(), root.commit_id(), other.commit_id()] {
        for snapshot in [&other, &cut] {
            for repo in [&repo, &fresh(&repo)] {
                let refused = repo.publish("main", snapshot, Some(base));
                assert!(
                    matches!(refused, Err(Error::UnrelatedLineage)),
                    "{refused:?}"
                );
                assert_eq!(repo.get_ref("main").unwrap(), tip);
            }
        }
    }
    // Equal commits are the same history, whoever has made them.
    let twin = fresh(&repo).checkout("main").unwrap();
    assert!(!twin.same_lineage(&main));
    let grown = repo.publish("main", &grow(&twin, "twin"), tip).unwrap();
    // A corrected commit has the ones before it in common with what it replaces.
    let corrected = repo.publish("main", &grow(&twin, "corrected"), Some(grown.commit_id()));
    let corrected = corrected.unwrap().commit_id();
    assert_eq!(repo.get_ref("main").unwrap(), Some(corrected));
    // On purpose.
    let id = repo.store(&other).unwrap();
    repo.update_ref("main", Some(id), Some(corrected)).unwrap();
    assert_eq!(repo.checkout("main").unwrap().node_count(), 0);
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

/// Three versions: a base with the nodes a, b and c, and two branches of it that add the edges
/// (a, b) and (b, c).
fn two_branches() -> [Snapshot; 3] {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let base = g.commit("base");
    let ours = commit(&base, "ours", |g| g.add_edge("a", "b", 1).unwrap());
    let theirs = commit(&base, "theirs", |g| g.add_edge("b", "c", 1).unwrap());
    [base, ours, theirs]
}

fn fresh(repo: &Repository) -> Repository {
    Repository::open(repo.path()).unwrap()
}

/// The reproduction of issue #461: the repository learns of `theirs` only through the merge, and
/// whoever loads the merge knows it only from the repository.
#[test]
fn what_a_merge_brought_in_can_be_reverted_after_a_reload() {
    let tmp = TempDir::new("merged");
    let [_, ours, theirs] = two_branches();
    let merged = merge(&ours, &theirs, "merge").unwrap();
    let undone = revert(&merged, theirs.version_id(), "undo").unwrap();
    assert_eq!(undone.edges(), [("a".into(), "b".into(), 1)]);
    let repo = Repository::init(tmp.path("r")).unwrap();
    repo.publish("main", &merged, None).unwrap();
    let copy = repo.clone_to(tmp.path("copy")).unwrap();
    for stored in [&repo, &copy] {
        for theirs_first in [true, false] {
            let handle = fresh(stored);
            if theirs_first {
                handle.load(theirs.commit_id()).unwrap();
            }
            let tip = handle.checkout("main").unwrap();
            let side = handle.load(theirs.commit_id()).unwrap();
            assert_eq!(side.to_bytes(), theirs.to_bytes());
            let again = revert(&tip, side.version_id(), "undo").unwrap();
            assert_eq!(again.commit_id(), undone.commit_id());
        }
    }
    // The handle that stored the merge remembers the versions that it was given.
    let side = repo.load(theirs.commit_id()).unwrap();
    assert!(side.same_version(&theirs));
    assert_eq!(side.to_bytes(), theirs.to_bytes());
}

/// The IDs in this test were recorded with a build that did not keep what a merge merged.
#[test]
fn only_the_objects_of_merges_have_a_new_format() {
    let tmp = TempDir::new("format-2");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let [base, ours, theirs] = two_branches();
    let merged = merge(&ours, &theirs, "merge").unwrap();
    // To such a build, a merge was a commit with these changes.
    let plain = commit(&ours, "merge", |g| g.add_edge("b", "c", 1).unwrap());
    assert_eq!(
        [&base, &ours, &theirs, &plain].map(|s| s.commit_id().to_string()),
        [
            "2f327e1f6b03b2d70eb6cdb055da763080206f28f192f6af31b73816fbae5644",
            "e4ab7e9699efd79364c6545904052ed58a5fa47fdeec26294ab5060f5a64034f",
            "9464d10a777748be2b91d5622a7afa5d67d07b2a4f4ce8f83f4d614c47b30f05",
            "2ee36409e6e0f982fe28f352404e201c01b264941f28cc302b5b7038995e65fd",
        ]
    );
    let object = |s: &Snapshot| object(&repo, repo.store(s).unwrap());
    let (old, new) = (object(&plain), object(&merged));
    let ours = ours.commit_id();
    assert_eq!(old[..11], *b"CHRCOMIT\x01\x00\x01");
    assert_eq!(old[11..43], *ours.as_bytes());
    let mut expected = b"CHRCOMIT\x02\x00\x02".to_vec();
    expected.extend(ours.as_bytes());
    expected.extend(theirs.commit_id().as_bytes());
    expected.extend(&old[43..]);
    assert_eq!(new, expected);
    // The old object still loads, and nobody knows what was merged there.
    let handle = fresh(&repo);
    let loaded = handle.load(plain.commit_id()).unwrap();
    assert_eq!(loaded.to_bytes(), merged.to_bytes());
    let side = handle.load(theirs.commit_id()).unwrap();
    assert!(matches!(
        revert(&loaded, side.version_id(), "undo"),
        Err(Error::NotInHistory { .. })
    ));
    let links = |id| handle.log(id).unwrap().pop().map(|c| (c.parent, c.merged));
    assert_eq!(links(plain.commit_id()), Some((Some(ours), None)));
    assert_eq!(
        links(merged.commit_id()),
        Some((Some(ours), Some(theirs.commit_id())))
    );
}

/// A version, with the numbers of the versions that the test made it on and merged into it.
struct Made {
    version: Snapshot,
    parent: Option<usize>,
    merged: Option<usize>,
}

impl Made {
    fn id(&self) -> CommitId {
        self.version.commit_id()
    }

    fn links(&self) -> impl Iterator<Item = usize> {
        [self.parent, self.merged].into_iter().flatten()
    }
}

/// A random history of about `steps` commits: on any version, merges of any two versions (of
/// merges, of ancestors, back and forth), and branches with merges that are rebased.
fn merged_history(rng: &mut Rng, steps: usize) -> Vec<Made> {
    let ids = ["a", "b", "c", "d"];
    let mut g = Graph::new(rng.below(2) == 0);
    g.add_nodes(ids).unwrap();
    let mut made = vec![Made {
        version: g.commit_at("root", 0).unwrap(),
        parent: None,
        merged: None,
    }];
    while made.len() < steps {
        let i = made.len();
        // Mostly recent versions, so that the histories get deep.
        let mut any = || {
            let last = i as u64;
            (last - 1 - rng.below(last.min(6)).max(rng.below(last) / 3)) as usize
        };
        let (from, other) = (any(), any());
        match rng.below(8) {
            0..4 => {
                let mut w = made[from].version.branch();
                for _ in 0..1 + rng.below(3) {
                    let (u, v) = (*rng.pick(&ids), *rng.pick(&ids));
                    let _ = match rng.below(9) {
                        0 => w.add_node(u),
                        1 => w.remove_node(u),
                        2..5 => w.add_edge(u, v, rng.below(3)),
                        5 => w.remove_edge(u, v),
                        6 => w.set_weight(u, v, rng.below(3)),
                        7 => w.set_edge_attr(u, v, &format!("e{}", rng.below(4)), 1i64),
                        _ => w.set_node_attr(u, &format!("n{}", rng.below(4)), rng.below(2) as i64),
                    };
                }
                made.push(Made {
                    version: w.commit(&format!("commit {i}")),
                    parent: Some(from),
                    merged: None,
                });
            }
            4..7 => {
                let (ours, theirs) = (&made[from].version, &made[other].version);
                let message = format!("merge {i}");
                let version = match rng.below(2) {
                    0 => merge(ours, theirs, &message),
                    _ => merge_at(ours, theirs, &message, i as i64),
                };
                match version {
                    Ok(version) => made.push(Made {
                        version,
                        parent: Some(from),
                        merged: Some(other),
                    }),
                    Err(Error::MergeConflict(_) | Error::InvalidArgument(_)) => {}
                    Err(e) => panic!("{e}"),
                }
            }
            _ => {
                // The commits up to `from` that `other` does not have, made again on `other`.
                let line = |v: usize| {
                    let line = std::iter::successors(Some(v), |&v| made[v].parent);
                    line.collect::<Vec<usize>>()
                };
                let onto = line(other);
                let (mut known, mut next) = (HashSet::new(), vec![other]);
                while let Some(v) = next.pop() {
                    if known.insert(v) {
                        next.extend(made[v].links());
                    }
                }
                let mut path = line(from);
                path.retain(|v| !known.contains(v));
                match rebase(&made[from].version, &made[other].version) {
                    Ok(tip) => {
                        let mut parent = other;
                        let new = tip.timeline().split_off(onto.len());
                        assert_eq!(new.len(), path.len());
                        for (&(id, ..), old) in new.iter().zip(path.into_iter().rev()) {
                            made.push(Made {
                                version: tip.ancestor(id).unwrap(),
                                parent: Some(parent),
                                merged: made[old].merged,
                            });
                            parent = made.len() - 1;
                        }
                    }
                    Err(Error::ReplayConflict { .. } | Error::TimeOrder { .. }) => {}
                    Err(e) => panic!("{e}"),
                }
            }
        }
    }
    made
}

/// What the history of version `v` holds, in the order that `log` promises: the history of its
/// parent, then that of the version it merged, then `v`, and every commit where it comes first.
fn holds(made: &[Made], v: usize) -> Vec<usize> {
    fn visit(made: &[Made], v: usize, seen: &mut HashSet<CommitId>, out: &mut Vec<usize>) {
        if seen.insert(made[v].id()) {
            for link in made[v].links() {
                visit(made, link, seen, out);
            }
            out.push(v);
        }
    }
    let mut out = Vec::new();
    visit(made, v, &mut HashSet::new(), &mut out);
    out
}

/// The commits that are stored, by their files and what is in packs.
fn stored(repo: &Repository) -> BTreeSet<CommitId> {
    let objects = repo.path().join("objects");
    let names = files(&objects).into_keys().map(|file| {
        let name = file.strip_prefix(&objects).unwrap().to_string_lossy();
        name.replace(['/', '\\'], "").parse().unwrap()
    });
    let packs = packs::packs(repo.path()).into_iter();
    let packed = packs.flat_map(|pack| packs::read(&std::fs::read(pack).unwrap()));
    names.chain(packed.map(|object| object.id)).collect()
}

/// What `revert` does, comparable across lineages.
fn undo(tip: &Snapshot, version: VersionId) -> Result<Snapshot, String> {
    revert(tip, version, "undo").map_err(|e| match e {
        Error::NotInHistory { .. } => "not in the history".into(),
        Error::InvalidArgument(_) => "the root".into(),
        Error::MergeConflict(conflicts) => format!("{conflicts:?}"),
        other => panic!("{other}"),
    })
}

/// Random histories are moved between two repositories, by directory and over HTTP, while refs
/// change, handles forget and collections run. At every step the repositories hold exactly the
/// commits, and move exactly the refs, that the bookkeeping of the test asks for, and what they
/// load behaves like the versions in memory.
#[test]
fn merges_match_a_model_of_histories() {
    let [
        mut merges,
        mut of_merges,
        mut undone,
        mut conflicts,
        mut refused,
        mut diverged,
    ] = [0; 6];
    for seed in 0..12 {
        let mut rng = Rng::new(461 + seed);
        let made = merged_history(&mut rng, 32);
        let held: Vec<Vec<usize>> = (0..made.len()).map(|v| holds(&made, v)).collect();
        // By their IDs: a commit that is rebased onto its own parent is the same commit.
        let ids = |v: usize| held[v].iter().map(|&c| made[c].id());
        let holds = |v: usize, c: usize| ids(v).any(|id| id == made[c].id());
        let merged = made.iter().filter_map(|m| Some((m.parent?, m.merged?)));
        for (parent, theirs) in merged {
            merges += 1;
            let is_merge = |v: usize| made[v].merged.is_some();
            of_merges += usize::from(is_merge(parent) || is_merge(theirs));
        }
        let tmp = TempDir::new("merges");
        let repos = ["here", "there"].map(|name| Repository::init(tmp.path(name)).unwrap());
        let server = RepositoryServer::start(fresh(&repos[1]), "127.0.0.1:0", None).unwrap();
        let remote = RemoteRepository::new(&server.url()).unwrap();
        // The refs of each repository, and the commits that it stores.
        let mut refs: [BTreeMap<&str, usize>; 2] = Default::default();
        let mut objects: [BTreeSet<CommitId>; 2] = Default::default();
        for step in 0..40 {
            let context = format!("seed {seed}, step {step}");
            let name = *rng.pick(&["main", "x", "y"]);
            let at = rng.below(2) as usize;
            match rng.below(8) {
                0..3 => {
                    let v = rng.below(made.len() as u64) as usize;
                    let id = repos[at].store(&made[v].version).unwrap();
                    let old = repos[at].get_ref(name).unwrap();
                    repos[at].update_ref(name, Some(id), old).unwrap();
                    refs[at].insert(name, v);
                    objects[at].extend(ids(v));
                }
                k @ 3..7 => {
                    // From one to the other: fast-forward or not at all, but the commits arrive.
                    let to = if k < 5 { 1 } else { 0 };
                    let moved = match k {
                        3 => repos[0].push(&repos[1], name),
                        4 => repos[0].push(&remote, name),
                        5 => repos[0].pull(&repos[1], name),
                        _ => repos[0].pull(&remote, name),
                    };
                    let Some(&new) = refs[1 - to].get(name) else {
                        assert!(matches!(moved, Err(Error::RefNotFound(_))), "{context}");
                        continue;
                    };
                    objects[to].extend(ids(new));
                    let old = refs[to].get(name).copied();
                    if old.is_none_or(|old| holds(new, old)) {
                        assert_eq!(moved.unwrap(), made[new].id(), "{context}");
                        refs[to].insert(name, new);
                    } else {
                        assert!(
                            matches!(moved, Err(Error::NotFastForward { .. })),
                            "{context}: {moved:?}"
                        );
                        diverged += 1;
                    }
                }
                _ => {
                    let reached: BTreeSet<CommitId> =
                        refs[at].values().flat_map(|&v| ids(v)).collect();
                    let report = collect(&repos[at]).unwrap();
                    let removed = objects[at].difference(&reached).copied();
                    assert_eq!(report.removed, removed.collect::<Vec<_>>(), "{context}");
                    assert_eq!((report.reachable, report.recent), (reached.len(), 0));
                    objects[at] = reached;
                    if rng.below(2) == 0 {
                        repos[at].forget();
                    }
                }
            }
            for (repo, objects) in repos.iter().zip(&objects) {
                assert_eq!(stored(repo), *objects, "{context}");
            }
            // Through a handle that remembers some of it.
            let Some(&tip) = refs[at].values().next() else {
                continue;
            };
            let c = *rng.pick(&held[tip]);
            let mut order = [tip, c];
            rng.shuffle(&mut order);
            let loads = order.map(|v| repos[at].load(made[v].id()).unwrap());
            for (v, loaded) in order.into_iter().zip(&loads) {
                assert_eq!(loaded.commit_id(), made[v].id(), "{context}");
                assert_eq!(loaded.to_bytes(), made[v].version.to_bytes(), "{context}");
            }
            let [a, b] = &loads;
            let (loaded, side) = if order[0] == tip { (a, b) } else { (b, a) };
            let expected = undo(&made[tip].version, made[c].version.version_id());
            let actual = undo(loaded, side.version_id());
            assert_eq!(
                actual.as_ref().map(Snapshot::commit_id),
                expected.as_ref().map(Snapshot::commit_id),
                "{context}"
            );
            undone += usize::from(actual.is_ok() && !side.is_ancestor_of(loaded));
            conflicts += usize::from(actual.is_err());
        }
        server.stop();
        for (repo, refs) in repos.iter().zip(&refs) {
            let handle = fresh(repo);
            for (name, &tip) in refs {
                let log = handle.log(made[tip].id()).unwrap();
                let entry = |c: usize| {
                    let (version, link) =
                        (&made[c].version, |v: Option<usize>| v.map(|v| made[v].id()));
                    let time = version.timestamp();
                    let links = (link(made[c].parent), link(made[c].merged));
                    (made[c].id(), links, version.message().to_string(), time)
                };
                let expected: Vec<_> = held[tip].iter().map(|&c| entry(c)).collect();
                let actual: Vec<_> = (log.into_iter())
                    .map(|c| (c.id, (c.parent, c.merged), c.message, c.timestamp))
                    .collect();
                assert_eq!(actual, expected, "seed {seed}, {name}");
                let tip_version = handle.checkout(name).unwrap();
                for _ in 0..8 {
                    let c = rng.below(made.len() as u64) as usize;
                    let id = made[c].id();
                    if !handle.contains(id) {
                        continue;
                    }
                    let inside = holds(tip, c);
                    assert_eq!(handle.is_ancestor(id, made[tip].id()).unwrap(), inside);
                    let version = handle.load(id).unwrap().version_id();
                    let refusal = undo(&tip_version, version).err();
                    assert_eq!(refusal == Some("not in the history".into()), !inside);
                    refused += usize::from(!inside);
                }
            }
        }
    }
    let counts = [merges, of_merges, undone, conflicts, refused, diverged];
    eprintln!("merges, of merges, undone, conflicts, refused, diverged: {counts:?}");
    assert!(counts.iter().all(|&n| n > 20), "{counts:?}");
}

/// A change that is committed twice is one commit with two versions. Whatever a handle was given
/// first, the versions that it loads contain each other, and share ancestors, as their commits do.
#[test]
fn versions_with_equal_commits_load_as_one() {
    let tmp = TempDir::new("twins");
    let root = Graph::directed().commit("root");
    let [a, b] = [(), ()].map(|()| grow(&root, "twin"));
    assert!(a.commit_id() == b.commit_id() && !a.same_version(&b));
    let (x, y) = (grow(&a, "x"), grow(&b, "y"));
    let joined = merge(&x, &y, "joined").unwrap();
    let direct = merge(&a, &b, "direct").unwrap();
    let all = [&a, &b, &x, &y, &joined, &direct];
    for (n, first) in [&joined, &direct, &x, &y, &a, &b].into_iter().enumerate() {
        let repo = Repository::init(tmp.path(&n.to_string())).unwrap();
        for version in [first].into_iter().chain(all) {
            repo.store(version).unwrap();
        }
        // What was given first is there as it was given, unless its two sides go on from two
        // versions of one commit.
        let loaded = repo.load(first.commit_id()).unwrap();
        assert!(loaded.same_lineage(first) && loaded.to_bytes() == first.to_bytes());
        assert_eq!(loaded.same_version(first), first.message() != "joined");
        let [twin, x, y] = [&a, &x, &y].map(|v| repo.load(v.commit_id()).unwrap());
        assert_eq!(common_ancestor(&x, &y), Ok(twin.version_id()));
        for tip in all {
            for commit in all {
                let held = repo.is_ancestor(commit.commit_id(), tip.commit_id());
                let version = repo.load(commit.commit_id()).unwrap().version_id();
                let undone = undo(&repo.load(tip.commit_id()).unwrap(), version);
                let what = format!("{} on {}, {n}", commit.message(), tip.message());
                assert_eq!(undone.is_ok(), held.unwrap(), "{what}: {undone:?}");
            }
        }
    }
}

/// The last commits are made again with the branches that began after the new root; branches that
/// began before it leave nothing but their changes.
#[test]
fn a_compacted_ref_keeps_the_branches_that_began_after_its_root() {
    let (mut kept, mut dropped, mut undone) = (0, 0, 0);
    for seed in 0..10 {
        let mut rng = Rng::new(97 + seed);
        let made = merged_history(&mut rng, 30);
        let tip = made.len() - 1;
        for keep in [0, 1, 3, 6] {
            let parent = |v: &usize| made[*v].parent;
            let cut = std::iter::successors(Some(tip), parent).nth(keep);
            let Some(cut) = cut.filter(|&v| made[v].parent.is_some()) else {
                continue; // Nothing comes before the last commits.
            };
            let within = |&v: &usize| std::iter::successors(Some(v), parent).any(|a| a == cut);
            let short: Vec<Made> = (0..made.len())
                .map(|v| Made {
                    version: made[v].version.clone(),
                    parent: made[v].parent.filter(within).filter(|_| v != cut),
                    merged: made[v].merged.filter(within).filter(|_| v != cut),
                })
                .collect();
            let expected = holds(&short, tip);

            let tmp = TempDir::new("compact-merges");
            let repo = Repository::init(tmp.path("r")).unwrap();
            repo.publish("main", &made[tip].version, None).unwrap();
            let id = repo.compact_ref("main", keep).unwrap().commit_id();
            let handle = fresh(&repo);
            let log = handle.log(id).unwrap();
            assert_eq!(log.len(), expected.len(), "seed {seed}, keep {keep}");
            let new = |v: usize| {
                let equal = |&c: &usize| made[c].id() == made[v].id();
                log[expected.iter().position(equal).unwrap()].id
            };
            let compacted = handle.load(id).unwrap();
            for (info, &v) in log.iter().zip(&expected) {
                assert_eq!(info.message, made[v].version.message());
                assert_eq!(info.parent, short[v].parent.map(new));
                assert_eq!(info.merged, short[v].merged.map(new));
                let version = handle.load(info.id).unwrap();
                assert_eq!(version.content_digest(), made[v].version.content_digest());
                if v == cut {
                    assert_eq!(info.timestamp, version.without_history().timestamp());
                    continue;
                }
                assert_eq!(info.timestamp, made[v].version.timestamp());
                kept += usize::from(info.merged.is_some());
                dropped += usize::from(info.merged.is_none() && made[v].merged.is_some());
                // Every commit can still be undone, as before.
                let content = |r: Result<Snapshot, String>| r.map(|s| s.content_digest());
                let before = content(undo(&made[tip].version, made[v].version.version_id()));
                let after = content(undo(&compacted, version.version_id()));
                assert_eq!(after, before, "seed {seed}, keep {keep}");
                undone += usize::from(after.is_ok() && !version.is_ancestor_of(&compacted));
            }
            // Nothing of the old history is needed any more.
            collect(&repo).unwrap();
            assert_eq!(stored(&repo), log.iter().map(|c| c.id).collect());
        }
    }
    let counts = [kept, dropped, undone];
    assert!(counts.iter().all(|&n| n > 5), "{counts:?}");
}

/// A version of the same commit in this lineage or, if `other`, in the one of another handle.
fn version_of(repo: &Repository, version: &Snapshot, other: bool) -> Snapshot {
    let id = repo.store(version).unwrap();
    if other {
        fresh(repo).load(id).unwrap()
    } else {
        version.clone()
    }
}

/// What a tip has merged is in its history: a publish neither replays it nor brings back what
/// others have taken back since.
#[test]
fn a_publish_never_replays_what_the_tip_has_merged() {
    for other in [false, true] {
        let tmp = TempDir::new("publish-held");
        let repo = Repository::init(tmp.path("r")).unwrap();
        let root = Graph::directed().commit("root");
        let base = Some(repo.publish("main", &root, None).unwrap().commit_id());
        let first = grow(&root, "first");
        let main = merge(&grow(&root, "main"), &first, "merge").unwrap();
        let without = commit(&main, "without", |g| g.remove_node("first").unwrap());
        let tip = repo.publish("main", &without, base).unwrap();
        // The writer of the first commit goes on, and still believes that `main` is at the root.
        let second = grow(&version_of(&repo, &first, other), "second");
        let out = repo.publish("main", &second, base).unwrap();
        assert_eq!(out.parent().unwrap().commit_id(), tip.commit_id());
        assert!(out.has_node("second") && !out.has_node("first"));
    }
}

#[test]
fn a_merge_that_is_replayed_records_the_same_commit() {
    for other in [false, true] {
        let tmp = TempDir::new("publish-merge");
        let repo = Repository::init(tmp.path("r")).unwrap();
        let root = Graph::directed().commit("root");
        let base = Some(repo.publish("main", &root, None).unwrap().commit_id());
        let side = grow(&root, "side");
        let mine = merge(&grow(&root, "mine"), &side, "merge").unwrap();
        let mine = version_of(&repo, &mine, other);
        repo.publish("main", &grow(&root, "theirs"), base).unwrap();
        let out = repo.publish("main", &mine, base).unwrap();
        for handle in [&repo, &fresh(&repo)] {
            let log = handle.log(out.commit_id()).unwrap();
            let messages: Vec<&str> = log.iter().map(|c| c.message.as_str()).collect();
            assert_eq!(messages, ["root", "theirs", "mine", "side", "merge"]);
            assert_eq!(log[4].merged, Some(side.commit_id()));
            let version = handle.load(side.commit_id()).unwrap().version_id();
            let undone = undo(&handle.checkout("main").unwrap(), version).unwrap();
            assert_eq!(undone.nodes(), ["mine".into(), "theirs".into()]);
        }
        // The version that `publish` returns is the one that the handle loads.
        assert!(repo.checkout("main").unwrap().same_version(&out));
    }
}

/// A merge holds both sides, whichever of them is its parent, so a ref at either one can move to
/// it.
#[test]
fn a_ref_can_move_to_a_merge_of_its_commit() {
    let tmp = TempDir::new("both-sides");
    let [here, there] = ["here", "there"].map(|n| Repository::init(tmp.path(n)).unwrap());
    let root = Graph::directed().commit("root");
    let (ours, theirs) = (grow(&root, "ours"), grow(&root, "theirs"));
    here.publish("main", &ours, None).unwrap();
    there.publish("main", &theirs, None).unwrap();
    let third = there.clone_to(tmp.path("third")).unwrap();
    assert!(matches!(
        here.push(&there, "main"),
        Err(Error::NotFastForward { .. })
    ));
    // What was fetched is merged into the local work, which stays the parent.
    let fetched = here.load(here.fetch(&there, "main").unwrap()).unwrap();
    let merged = merge(&here.checkout("main").unwrap(), &fetched, "merge").unwrap();
    // The writer took the local ref for older than it is: there is nothing to replay all the same.
    let base = Some(root.commit_id());
    let published = here.publish("main", &merged, base).unwrap();
    let id = merged.commit_id();
    assert_eq!(published.commit_id(), id);
    assert_eq!(here.push(&there, "main").unwrap(), id);
    assert_eq!(third.pull(&there, "main").unwrap(), id);
    assert!(there.is_ancestor(theirs.commit_id(), id).unwrap());
    // Not the other way round, and not beside it.
    assert!(!there.is_ancestor(id, theirs.commit_id()).unwrap());
    there.publish("side", &grow(&theirs, "side"), None).unwrap();
    here.publish("side", &merged, None).unwrap();
    assert!(matches!(
        here.push(&there, "side"),
        Err(Error::NotFastForward { .. })
    ));
    // An update may merge the tip that it was given, but not leave it out.
    let own = grow(&root, "own");
    let update = |edit: fn(&Snapshot, &Snapshot) -> Snapshot| {
        repo_update(&there, |tip| {
            edit(&there.load(own.commit_id()).unwrap(), tip)
        })
    };
    there.store(&own).unwrap();
    let updated = update(|own, tip| merge(own, tip, "update").unwrap()).unwrap();
    assert_eq!(updated.nodes().len(), 3);
    assert_eq!(there.get_ref("main").unwrap(), Some(updated.commit_id()));
    let error = update(|own, _| merge(own, &own.parent().unwrap(), "lost").unwrap()).unwrap_err();
    assert!(matches!(error, Error::InvalidArgument(_)), "{error:?}");
}

/// Updates `main`, which exists.
fn repo_update(repo: &Repository, edit: impl Fn(&Snapshot) -> Snapshot) -> Result<Snapshot, Error> {
    repo.update("main", |tip| Ok(edit(tip.unwrap())))
}

/// Writes the object of a merge `id` whose header names `parent` and `merged`: a corrupted one.
fn forge_merge(repo: &Repository, id: CommitId, parent: CommitId, merged: CommitId) {
    let links = [parent, merged].map(|link| *link.as_bytes()).concat();
    let file = object_file(repo, id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, [b"CHRCOMIT\x02\x00\x02".as_slice(), &links].concat()).unwrap();
}

/// Random headers of merges, some of which lead back to themselves. That two of them lead to the
/// same commit is no circle.
#[test]
fn circles_through_merged_versions_are_detected() {
    let tmp = TempDir::new("merged-circles");
    let mut rng = Rng::new(1);
    let mut counts = [0; 2];
    for shape in 0..60 {
        let repo = Repository::init(tmp.path(&format!("{shape}"))).unwrap();
        let root = repo.store(&Graph::directed().commit("root")).unwrap();
        let stranger = repo.store(&Graph::directed().commit("stranger")).unwrap();
        // Up to 13 commits fit on the first page of a transfer; 40 do not.
        let n = if shape % 10 == 0 {
            40
        } else {
            2 + rng.below(12) as usize
        };
        let id = |k: usize| format!("{k:064x}").parse::<CommitId>().unwrap();
        let target = |k: usize| if k < n { id(k) } else { root };
        let mut links: Vec<[usize; 2]> = (0..n)
            .map(|k| [(); 2].map(|()| k + 1 + rng.below((n - k) as u64) as usize))
            .collect();
        if rng.below(2) == 0 {
            let k = rng.below(n as u64) as usize;
            links[k][rng.below(2) as usize] = rng.below(k as u64 + 1) as usize;
        }
        for (k, &[parent, merged]) in links.iter().enumerate() {
            forge_merge(&repo, id(k), target(parent), target(merged));
        }
        // The model: every commit that commit 0 leads to, and whether one leads back to itself.
        let reach = |from: usize| {
            let (mut seen, mut next) = (BTreeSet::new(), vec![from]);
            while let Some(k) = next.pop() {
                for link in links.get(k).into_iter().flatten() {
                    if seen.insert(*link) {
                        next.push(*link);
                    }
                }
            }
            seen
        };
        let reached = reach(0);
        let mut visited: Vec<usize> = reached.iter().copied().chain([0]).collect();
        visited.sort();
        visited.dedup();
        let circle = visited.iter().any(|&k| reach(k).contains(&k));
        counts[usize::from(circle)] += 1;
        let context = format!("{n}: {links:?}");
        let leads_back = |e: &Error, words: &[&str]| match e {
            Error::InvalidFormat(m) => words.iter().any(|w| m.contains(w)),
            _ => false,
        };
        let found = repo.is_ancestor(stranger, id(0));
        repo.update_ref("next", Some(stranger), None).unwrap();
        let moved = repo.remote_fast_forward("next", id(0));
        let listed = repo.remote_chain(id(0), 64);
        repo.update_ref("bad", Some(id(0)), None).unwrap();
        let other = Repository::init(tmp.path("other")).unwrap();
        let pushed = repo.push(&other, "bad").unwrap_err();
        if circle {
            for error in [found.unwrap_err(), moved.unwrap_err()] {
                assert!(leads_back(&error, &["leads back"]), "{context}: {error:?}");
            }
            assert!(
                leads_back(&listed.unwrap_err(), &["leads back"]),
                "{context}"
            );
            let words = ["leads back", "comes twice"];
            assert!(leads_back(&pushed, &words), "{context}: {pushed:?}");
        } else {
            assert!(!found.unwrap(), "{context}");
            assert!(
                matches!(moved, Err(Error::NotFastForward { .. })),
                "{context}"
            );
            assert_eq!(listed.unwrap().len(), visited.len(), "{context}");
            assert!(repo.is_ancestor(root, id(0)).unwrap(), "{context}");
            // Only the contents are wrong then.
            assert!(
                leads_back(&pushed, &["does not match its ID"]),
                "{pushed:?}"
            );
        }
    }
    assert!(counts.iter().all(|&n| n > 10), "{counts:?}");
}

/// A load goes along two lines of descent, and what the handle remembers can change in between: all
/// the time here, so a load that began again from nothing would never end. Versions that were loaded
/// without a [`Repository::forget`] in between belong together.
#[test]
fn merges_load_while_their_handle_forgets() {
    let tmp = TempDir::new("forgetful");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let mut main = Graph::directed().commit("root");
    let mut sides = Vec::new();
    for k in 0..6 {
        let side = grow(&main, &format!("side {k}"));
        main = merge(&grow(&main, &format!("main {k}")), &side, "merge").unwrap();
        sides.push(side.commit_id());
    }
    let tip = repo.publish("main", &main, None).unwrap().commit_id();
    let fit = |loads: &[Snapshot; 2]| {
        let merged = loads.iter().find(|s| s.commit_id() == tip).unwrap();
        let side = loads.iter().find(|s| s.commit_id() != tip).unwrap();
        undo(merged, side.version_id()).map(|_| ())
    };
    let done = AtomicBool::new(false);
    // Odd while the handle forgets.
    let forgets = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let finish = Finish(&done);
        let loaders: Vec<_> = (0..3)
            .map(|k| {
                let (repo, sides, forgets) = (&repo, &sides, &forgets);
                s.spawn(move || {
                    let mut rng = Rng::new(k);
                    for _ in 0..150 {
                        let mut ids = [tip, *rng.pick(sides)];
                        rng.shuffle(&mut ids);
                        let before = forgets.load(Ordering::SeqCst);
                        let loads = ids.map(|id| repo.load(id).unwrap());
                        let after = forgets.load(Ordering::SeqCst);
                        assert_eq!(loads.each_ref().map(Snapshot::commit_id), ids);
                        if before == after && before % 2 == 0 {
                            assert_eq!(fit(&loads), Ok(()));
                        }
                    }
                })
            })
            .collect();
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                forgets.fetch_add(1, Ordering::SeqCst);
                repo.forget();
                let n = forgets.fetch_add(1, Ordering::SeqCst);
                match n / 2 % 64 {
                    // Now and then the loads have some time.
                    0 => std::thread::sleep(Duration::from_millis(2)),
                    _ => std::thread::yield_now(),
                }
            }
        });
        for loader in loaders {
            loader.join().unwrap();
        }
        drop(finish);
    });
    for side in sides {
        assert_eq!(fit(&[tip, side].map(|id| repo.load(id).unwrap())), Ok(()));
    }
}

/// The Explorer of Windows leaves such files in the directories that it shows.
#[test]
fn files_of_other_programs_among_the_refs_are_no_refs() {
    let tmp = TempDir::new("foreign");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let (main, _) = main_and_trial(&repo);
    let tip = main[1].commit_id();
    repo.update_ref("topic/one", Some(tip), None).unwrap();
    // A ref can have such a name all the same.
    repo.update_ref("topic/thumbs.db", Some(tip), None).unwrap();
    let refs = repo.refs().unwrap();
    assert!(refs.contains(&("topic/thumbs.db".to_string(), tip)));
    let below = |name: &str| repo.path().join("refs").join(name);
    std::fs::write(below("desktop.ini"), "[.ShellClassInfo]\r\n").unwrap();
    std::fs::write(below("topic/Desktop.ini"), "\u{feff}[x]\r\n").unwrap();
    std::fs::write(below("Thumbs.db"), [0xd0, 0xcf, 0x11, 0xe0]).unwrap();
    assert_eq!(repo.refs().unwrap(), refs);
    collect(&repo).unwrap();
    let copy = repo.clone_to(tmp.path("copy")).unwrap();
    assert_eq!(copy.refs().unwrap(), refs);
    // Everything else can be a damaged ref of ours. The error names its file.
    std::fs::write(below("topic/notes.txt"), "hello").unwrap();
    let errors = [
        repo.refs().map(drop),
        repo.gc(&GcOptions::new()).map(drop),
        repo.get_ref("topic/notes.txt").map(drop),
        repo.clone_to(tmp.path("second")).map(drop),
    ];
    for error in errors {
        let error = error.unwrap_err().to_string();
        assert!(error.contains("refs/topic/notes.txt"), "{error}");
        assert!(error.contains("delete it"), "{error}");
    }
}

/// What can be unusual about the directory of a repository that somebody has a handle to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Unusual {
    /// It has been moved away, and nothing is there.
    Moved,
    /// The volume is no longer mounted: an empty directory is there.
    Unmounted,
    /// All its files are read-only, as copies from another medium can be.
    ReadOnlyFiles,
    /// Nobody may add files to it, or to a directory in it.
    NoNewFiles,
}

/// The repository of the functions below, with a commit that no ref reaches. `cold` has read nothing yet.
struct Scene {
    tmp: TempDir,
    cold: Repository,
    /// With one more commit on `main`, and a ref that the first one does not have.
    other: Repository,
    _server: RepositoryServer,
    remote: RemoteRepository,
    /// The commits of `main`.
    main: [Snapshot; 2],
    /// On the second one, stored in neither.
    new: Snapshot,
}

impl Scene {
    fn new() -> Scene {
        let tmp = TempDir::new("unusual");
        let repo = Repository::init(tmp.path("r")).unwrap();
        let (main, _) = main_and_trial(&repo);
        let other = repo.clone_to(tmp.path("other")).unwrap();
        let tip = Some(main[1].commit_id());
        other
            .publish("main", &grow(&main[1], "another"), tip)
            .unwrap();
        other.publish("extra", &main[1], None).unwrap();
        repo.store(&grow(&main[1], "garbage")).unwrap();
        let open = || {
            let handle = Repository::open(repo.path()).unwrap();
            handle.with_lock_timeout(Duration::from_secs(60))
        };
        let server = RepositoryServer::start(open(), "127.0.0.1:0", None).unwrap();
        Scene {
            cold: open(),
            remote: RemoteRepository::new(&server.url()).unwrap(),
            _server: server,
            other,
            new: grow(&main[1], "new"),
            main,
            tmp,
        }
    }

    fn tip(&self) -> Option<CommitId> {
        Some(self.main[1].commit_id())
    }

    /// Makes the directory `unusual`; `false` if this user has all rights all the same.
    fn make(&self, unusual: Unusual) -> bool {
        let root = self.cold.path();
        match unusual {
            Unusual::Moved | Unusual::Unmounted => {
                std::fs::rename(root, self.tmp.path("volume")).unwrap();
                if unusual == Unusual::Unmounted {
                    std::fs::create_dir(root).unwrap();
                }
                true
            }
            Unusual::ReadOnlyFiles => {
                files(root).keys().for_each(|file| read_only(file, true));
                true
            }
            Unusual::NoNewFiles => {
                directories(root).iter().for_each(|dir| closed(dir, true));
                let probe = root.join("refs").join("probe");
                let closed = std::fs::write(&probe, "").is_err();
                let _ = std::fs::remove_file(probe);
                closed
            }
        }
    }

    /// Makes it possible to delete the directory.
    fn restore(&self) {
        let root = self.cold.path();
        if root.is_dir() {
            directories(root).iter().for_each(|dir| closed(dir, false));
            files(root).keys().for_each(|file| read_only(file, false));
        }
    }
}

fn read_only(file: &Path, read_only: bool) {
    let mut permissions = std::fs::metadata(file).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(if read_only { 0o444 } else { 0o644 });
    }
    #[cfg(not(unix))]
    permissions.set_readonly(read_only);
    std::fs::set_permissions(file, permissions).unwrap();
}

/// `dir` and the directories below it.
fn directories(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![dir.to_path_buf()];
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(directories(&path));
        }
    }
    out
}

/// Whether nobody may add a file or a directory to `dir`.
fn closed(dir: &Path, closed: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if closed { 0o555 } else { 0o755 };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let mut icacls = std::process::Command::new("icacls");
        let icacls = match closed {
            true => icacls.arg(dir).arg("/deny").arg(format!("{user}:(WD,AD)")),
            false => icacls.arg(dir).arg("/remove:d").arg(user),
        };
        let _ = icacls.stdout(std::process::Stdio::null()).status();
    }
}

/// Longer than Windows needs to be sure of a missing right (two seconds) a few times, and shorter than the time in which
/// a deletion must end (10 s).
const LIMIT: Duration = Duration::from_secs(8);

/// What a public function of [`Repository`] is expected to give.
struct Row {
    name: &'static str,
    run: fn(&Scene) -> Result<(), Error>,
    gone: &'static str,
    read_only: &'static str,
    /// Windows does not replace a file that is read-only.
    read_only_on_windows: &'static str,
    no_new_files: &'static str,
}

const ROWS: &[Row] = &[
    Row {
        name: "init",
        run: |s| Repository::init(s.cold.path()).map(drop),
        gone: "done",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "open",
        run: |s| Repository::open(s.cold.path()).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "contains",
        run: |s| match s.cold.contains(s.main[1].commit_id()) {
            true => Ok(()),
            false => Err(Error::CommitNotFound(String::new())),
        },
        gone: "CommitNotFound",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "store, a new commit",
        run: |s| s.cold.store(&s.new).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "Io",
    },
    Row {
        name: "store, a commit that is there",
        run: |s| s.cold.store(&s.main[1]).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "load",
        run: |s| s.cold.load(s.main[1].commit_id()).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "log",
        run: |s| s.cold.log(s.main[1].commit_id()).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "log_limited",
        run: |s| s.cold.log_limited(s.main[1].commit_id(), 1).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "is_ancestor",
        run: |s| {
            s.cold
                .is_ancestor(s.main[0].commit_id(), s.main[1].commit_id())
                .map(drop)
        },
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "get_ref",
        run: |s| s.cold.get_ref("main").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "get_ref, one that never was",
        run: |s| s.cold.get_ref("no/such").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "refs",
        run: |s| s.cold.refs().map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "checkout",
        run: |s| s.cold.checkout("main").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "update_ref, a new ref",
        run: |s| s.cold.update_ref("new/ref", s.tip(), None),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "Io",
    },
    Row {
        name: "update_ref, a move",
        run: |s| {
            s.cold
                .update_ref("main", Some(s.main[0].commit_id()), s.tip())
        },
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "update_ref, a deletion",
        run: |s| s.cold.update_ref("main", None, s.tip()),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done or Io",
        no_new_files: "Io",
    },
    Row {
        name: "update_ref, the deletion of a ref that is not there",
        run: |s| s.cold.update_ref("no/such", None, None),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "publish, a new ref",
        run: |s| s.cold.publish("new", &s.new, None).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "Io",
    },
    Row {
        name: "publish",
        run: |s| s.cold.publish("main", &s.new, s.tip()).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "publish_with",
        run: |s| {
            s.cold
                .publish_with("main", &s.new, s.tip(), Nodes::Implied)
                .map(drop)
        },
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "publish_checked",
        run: |s| {
            s.cold
                .publish_checked("main", &s.new, s.tip(), Nodes::Explicit, |_| {
                    Ok::<_, Error>(())
                })
                .map(drop)
        },
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "update",
        run: |s| {
            let edit = |tip: Option<&Snapshot>| {
                Ok::<_, Error>(match tip {
                    Some(tip) => grow(tip, "updated"),
                    None => Graph::directed().commit("begun again"),
                })
            };
            s.cold.update("main", edit).map(drop)
        },
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "compact_ref",
        run: |s| s.cold.compact_ref("main", 0).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "push from it",
        run: |s| s.cold.push(&s.other, "trial").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "push to it",
        run: |s| s.other.push(&s.cold, "main").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "push to it over HTTP",
        run: |s| s.other.push(&s.remote, "main").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "push of a new ref to it over HTTP",
        run: |s| s.other.push(&s.remote, "extra").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "Io",
    },
    Row {
        name: "fetch",
        run: |s| s.cold.fetch(&s.other, "main").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "Io",
    },
    Row {
        name: "fetch from it over HTTP",
        run: |s| s.other.fetch(&s.remote, "trial").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "pull",
        run: |s| s.cold.pull(&s.other, "main").map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "clone_to",
        run: |s| s.cold.clone_to(s.tmp.path("clone")).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "clone_from, over HTTP",
        run: |s| Repository::clone_from(&s.remote, s.tmp.path("clone")).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "clone_from, onto it",
        run: |s| Repository::clone_from(&s.other, s.cold.path()).map(drop),
        gone: "done",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "copy_refs_from",
        run: |s| s.cold.copy_refs_from(&s.other),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "Io",
        no_new_files: "Io",
    },
    Row {
        name: "gc",
        run: |s| collect(&s.cold).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done or Io",
        no_new_files: "Io",
    },
    Row {
        name: "gc, a dry run",
        run: |s| s.cold.gc(&GcOptions::new().with_dry_run(true)).map(drop),
        gone: "Io",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
    Row {
        name: "forget",
        run: |s| {
            s.cold.forget();
            Ok(())
        },
        gone: "done",
        read_only: "done",
        read_only_on_windows: "done",
        no_new_files: "done",
    },
];

/// Every public function that reads or writes files, against a directory in which something is not as
/// usual, with the error that it gives. None waits as long as for a deletion, or for a lock.
#[test]
fn every_function_says_soon_what_is_wrong_with_the_directory() {
    let states = [
        Unusual::Moved,
        Unusual::Unmounted,
        Unusual::ReadOnlyFiles,
        Unusual::NoNewFiles,
    ];
    let mut wrong = Vec::new();
    for unusual in states {
        for row in ROWS {
            let attempt = || {
                let scene = Scene::new();
                let made = scene.make(unusual);
                let begun = Instant::now();
                let result = (row.run)(&scene);
                let took = begun.elapsed();
                let root = scene.cold.path();
                let left = match unusual {
                    Unusual::Moved => root.exists(),
                    Unusual::Unmounted => !tree(root).is_empty(),
                    _ => false,
                };
                scene.restore();
                (made, result, took, left)
            };
            // (A machine that is busy has three attempts.)
            let soon = (0..2).map(|_| attempt()).find(|done| done.2 <= LIMIT);
            let (made, result, took, left) = soon.unwrap_or_else(attempt);
            if !made {
                continue;
            }
            let expected = match unusual {
                Unusual::Moved | Unusual::Unmounted => row.gone,
                Unusual::ReadOnlyFiles if cfg!(windows) => row.read_only_on_windows,
                Unusual::ReadOnlyFiles => row.read_only,
                Unusual::NoNewFiles => row.no_new_files,
            };
            let found = match &result {
                Ok(()) => "done",
                Err(Error::Io { .. }) => "Io",
                Err(Error::CommitNotFound(_)) => "CommitNotFound",
                Err(_) => "another error",
            };
            // The file system has said why, but a server passes only the text on.
            let codeless = matches!(
                &result,
                Err(Error::Io {
                    raw_os_error: None,
                    ..
                })
            );
            // Where there is no repository, only these create one.
            let creates = ["init", "clone_from, onto it"].contains(&row.name);
            if !expected.split(" or ").any(|e| e == found)
                || took > LIMIT
                || left && !creates
                || codeless && !row.name.contains("HTTP")
            {
                wrong.push(format!(
                    "{unusual:?}, {}: {result:?} after {took:?}, created something: {left}",
                    row.name
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A directory in the place of a file is named at once, and does not matter to what has another copy.
#[test]
fn a_directory_in_the_place_of_a_file_is_named_at_once() {
    type Call<'a> = &'a dyn Fn() -> Result<(), Error>;
    let soon = |what: &str, run: Call<'_>| {
        let attempt = || {
            let begun = Instant::now();
            (run(), begun.elapsed())
        };
        let soon = (0..2).map(|_| attempt()).find(|done| done.1 <= LIMIT);
        let (result, took) = soon.unwrap_or_else(attempt);
        assert!(took <= LIMIT, "{what}: {took:?}");
        result
    };
    let names = |what: &str, place: &Path, run: Call<'_>| match soon(what, run) {
        Err(Error::Io { path, .. }) => assert_eq!(Path::new(&path), place, "{what}"),
        other => panic!("{what}: {other:?}"),
    };
    let now = || GcOptions::new().with_min_age(Duration::ZERO);
    for packed in [false, true] {
        let tmp = TempDir::new("directory");
        let c0 = Graph::directed().commit("c0");
        let c1 = grow(&c0, "c1");
        let other = Repository::init(tmp.path("other")).unwrap();
        other.publish("main", &c1, None).unwrap();
        let make = |name: &str, tip: &Snapshot| {
            let repo = Repository::init(tmp.path(name)).unwrap();
            loose(&repo, || repo.publish("main", tip, None).unwrap());
            if packed {
                pack(&repo);
            }
            repo
        };

        // An object: of the commit itself if it is packed, otherwise of the one that a new commit is on.
        let of = if packed { &c1 } else { &c0 };
        let repo = make("object", of);
        let place = object_file(&repo, of.commit_id());
        if !packed {
            packs::remove(repo.path(), of.commit_id());
        }
        std::fs::create_dir_all(&place).unwrap();
        let store = || fresh(&repo).store(&c1).map(drop);
        let fetch = || fresh(&repo).fetch(&other, "main").map(drop);
        let pull = || fresh(&repo).pull(&other, "main").map(drop);
        let calls: [(&str, Call<'_>); 3] = [("store", &store), ("fetch", &fetch), ("pull", &pull)];
        for (what, call) in calls {
            match packed {
                true => soon(what, call).unwrap(),
                false => names(what, &place, call),
            }
        }
        assert!(place.is_dir());

        // The name in the trash of something that a collection moves there.
        let repo = make("trash", &c1);
        let garbage = grow(&c1, "garbage");
        loose(&repo, || repo.store(&garbage).unwrap());
        let place = if packed {
            pack(&repo);
            let holds = |pack: &PathBuf| {
                let bytes = std::fs::read(pack).unwrap();
                let id = garbage.commit_id();
                bytes.windows(32).any(|w| w == id.as_bytes())
            };
            let mut all = packs::packs(repo.path()).into_iter();
            all.find(holds).unwrap().with_extension("pack.trash")
        } else {
            object_file(&repo, garbage.commit_id()).with_extension("trash")
        };
        std::fs::create_dir(&place).unwrap();
        names("gc", &place, &|| repo.gc(&now()).map(drop));
        assert!(repo.contains(garbage.commit_id()));

        // The marker.
        let repo = make("marker", &c1);
        let place = repo.path().join("CHRONOGRAPH-REPOSITORY");
        std::fs::remove_file(&place).unwrap();
        std::fs::create_dir(&place).unwrap();
        names("open", &place, &|| Repository::open(repo.path()).map(drop));
        names("init", &place, &|| Repository::init(repo.path()).map(drop));
    }
}

/// Damages the object of `id` in one of the ways that a disk or a person does, and says whether it is
/// missing then (and not damaged).
fn damage(rng: &mut Rng, repo: &Repository, id: CommitId) -> bool {
    let file = object_file(repo, id);
    let mut bytes = object(repo, id);
    let packed = !file.exists();
    match rng.below(if packed { 4 } else { 6 }) {
        0 => {
            packs::remove(repo.path(), id);
            return true;
        }
        1 => bytes.truncate(rng.below(bytes.len() as u64) as usize),
        2 => {
            let at = rng.below(bytes.len() as u64) as usize;
            bytes[at] ^= 1 << rng.below(8);
        }
        3 => bytes.clear(),
        kind => {
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
            if kind == 4 {
                std::fs::write(file.join("something"), "else").unwrap();
            }
            return false;
        }
    }
    packs::set_bytes(repo.path(), id, &bytes);
    false
}

/// What is found from `starts` by somebody who cannot see what is behind the commits in `broken`.
fn seen(
    links: &BTreeMap<CommitId, Vec<CommitId>>,
    starts: &[CommitId],
    broken: &BTreeSet<CommitId>,
) -> BTreeSet<CommitId> {
    let (mut seen, mut open) = (BTreeSet::new(), starts.to_vec());
    while let Some(id) = open.pop() {
        if seen.insert(id) && !broken.contains(&id) {
            open.extend(&links[&id]);
        }
    }
    seen
}

/// Compares a report with what is seen from `refs`.
fn assert_found(
    report: &VerifyReport,
    links: &BTreeMap<CommitId, Vec<CommitId>>,
    refs: &[(String, CommitId)],
    broken: &BTreeMap<CommitId, bool>,
) {
    let all: BTreeSet<CommitId> = broken.keys().copied().collect();
    let tips: Vec<CommitId> = refs.iter().map(|r| r.1).collect();
    let found = seen(links, &tips, &all);
    let of = |missing: bool| {
        let ids = found.iter().filter(|id| broken.get(id) == Some(&missing));
        ids.copied().collect::<Vec<_>>()
    };
    assert_eq!(report.missing, of(true));
    let damaged: Vec<CommitId> = report.damaged.iter().map(|d| d.0).collect();
    assert_eq!(damaged, of(false));
    assert_eq!(report.intact, found.difference(&all).count());
    assert_eq!(report.is_ok(), found.is_disjoint(&all));
    let mut concerned = Vec::new();
    for (name, tip) in refs {
        let ids: Vec<CommitId> = seen(links, &[*tip], &all)
            .intersection(&all)
            .copied()
            .collect();
        if !ids.is_empty() {
            concerned.push((name.clone(), ids));
        }
    }
    assert_eq!(report.refs, concerned);
}

#[test]
fn damaged_histories_are_found_and_mended() {
    let contents = |repo: &Repository| {
        let root = repo.path().to_path_buf();
        let files = files(&root).into_iter();
        let short = files.map(|(p, (b, _))| (p.strip_prefix(&root).unwrap().to_path_buf(), b));
        let mut contents: BTreeMap<_, _> = short.collect();
        // What is in packs, as if it had files.
        contents.retain(|file, _| !file.starts_with("packs"));
        for id in stored(repo) {
            let file = object_file(repo, id);
            let file = file.strip_prefix(&root).unwrap().to_path_buf();
            contents.insert(file, object(repo, id));
        }
        contents
    };
    for seed in 0..24 {
        let mut rng = Rng::new(0xda3a + seed);
        let tmp = TempDir::new("verify");
        let made = merged_history(&mut rng, 40);
        let id_of = |v: usize| made[v].id();
        let links: BTreeMap<CommitId, Vec<CommitId>> = made
            .iter()
            .map(|m| (m.id(), m.links().map(id_of).collect()))
            .collect();
        let repo = Repository::init(tmp.path("repo")).unwrap();
        let mut refs = Vec::new();
        for i in 0..4 {
            let v = if i == 0 {
                made.len() - 1
            } else {
                rng.below(made.len() as u64) as usize
            };
            let name = format!("r{i}");
            repo.publish(&name, &made[v].version, None).unwrap();
            refs.push((name, id_of(v)));
        }
        let tips: Vec<CommitId> = refs.iter().map(|r| r.1).collect();
        let stored: Vec<CommitId> = seen(&links, &tips, &BTreeSet::new()).into_iter().collect();
        let intact = repo.clone_to(tmp.path("intact")).unwrap();
        let partial = repo.clone_to(tmp.path("partial")).unwrap();
        assert_found(&repo.verify(None).unwrap(), &links, &refs, &BTreeMap::new());

        let mut broken = BTreeMap::new();
        let mut lacking = BTreeSet::new();
        for &id in &stored {
            if rng.below(4) == 0 {
                broken.insert(id, damage(&mut rng, &repo, id));
            }
            if rng.below(6) == 0 {
                damage(&mut rng, &partial, id);
                lacking.insert(id);
            }
        }
        let before = files(repo.path());
        let mut calls = Vec::new();
        let report = repo
            .verify_with(None, |n| {
                calls.push(n);
                Ok::<_, Error>(())
            })
            .unwrap();
        assert_found(&report, &links, &refs, &broken);
        let looked = report.intact + report.missing.len() + report.damaged.len();
        assert_eq!(calls, (1..=looked).collect::<Vec<_>>());
        let one = *rng.pick(&stored);
        let report = repo.verify(Some(one)).unwrap();
        let all: BTreeSet<CommitId> = broken.keys().copied().collect();
        let found = seen(&links, &[one], &all);
        let mut wrong = report.missing.clone();
        wrong.extend(report.damaged.iter().map(|d| d.0));
        wrong.sort();
        assert!(wrong.iter().eq(found.intersection(&all)));
        for (name, tip) in &refs {
            let leads = seen(&links, &[*tip], &all);
            let ids: Vec<_> = wrong.iter().filter(|id| leads.contains(id)).collect();
            let told = report.refs.iter().find(|r| r.0 == *name);
            assert!(told.map_or(&[][..], |r| &r.1).iter().eq(ids));
        }
        assert_eq!(files(repo.path()), before, "verify changes nothing");

        // From a source that is damaged itself, in this process or behind a server.
        let mut left = broken.clone();
        left.retain(|id, _| lacking.contains(id));
        let reached = seen(&links, &tips, &left.keys().copied().collect());
        let mended: Vec<CommitId> = broken
            .keys()
            .filter(|&id| reached.contains(id) && !left.contains_key(id))
            .copied()
            .collect();
        let report = if seed % 2 == 0 {
            repo.repair(&partial).unwrap()
        } else {
            let server = RepositoryServer::start(partial, "127.0.0.1:0", None).unwrap();
            let remote = RemoteRepository::new(&server.url()).unwrap();
            let report = repo.repair(&remote).unwrap();
            server.stop();
            report
        };
        assert_eq!(report.mended, mended);
        // What nobody could see has stayed as it was.
        broken.retain(|id, _| !mended.contains(id));
        assert_found(&report.left, &links, &refs, &broken);
        assert_eq!(report.left, repo.verify(None).unwrap());

        // A version in memory has its own history, and the intact copy the rest.
        let report = repo.repair_from(&made[made.len() - 1].version).unwrap();
        let own = seen(&links, &tips[..1], &BTreeSet::new());
        broken.retain(|id, _| !own.contains(id));
        assert_found(&report.left, &links, &refs, &broken);
        assert!(repo.repair(&intact).unwrap().left.is_ok());
        assert_eq!(contents(&repo), contents(&intact));
        assert_eq!(repo.repair(&intact).unwrap().mended, []);
        for (name, tip) in &refs {
            assert_eq!(fresh(&repo).checkout(name).unwrap().commit_id(), *tip);
        }
    }
}

/// The newest commit is in one pack and has a file of its own. One of the two is damaged.
#[test]
fn one_damaged_copy_of_two_changes_nothing() {
    let tmp = TempDir::new("two-copies");
    let line = line(5);
    let good = Repository::init(tmp.path("good")).unwrap();
    good.publish("main", &line[4], None).unwrap();
    pack(&good);
    let tip = line[4].commit_id();
    let bytes = object(&good, tip);
    let parent = bytes
        .windows(32)
        .position(|w| w == line[3].commit_id().as_bytes())
        .unwrap();
    let changed = |at: usize| {
        let mut bytes = bytes.clone();
        bytes[at] ^= 1;
        bytes
    };
    let cases = [
        ("cut", bytes[..5].to_vec()),
        ("empty", Vec::new()),
        ("another magic", changed(0)),
        ("another parent", changed(parent + 3)),
        ("another end", changed(bytes.len() - 1)),
    ];
    let asked = |repo: &Repository| {
        let page = |after| repo.log_page(tip, 2, after).unwrap();
        (
            page(None),
            page(Some(tip)),
            repo.is_ancestor(line[0].commit_id(), tip).unwrap(),
            repo.is_ancestor(tip, line[0].commit_id()).unwrap(),
        )
    };
    let expected = asked(&good);
    for (case, wrong) in cases {
        for file in [false, true] {
            let what = format!("{case}, {}", if file { "the file" } else { "in the pack" });
            let repo = Repository::init(tmp.path(&what)).unwrap();
            repo.publish("main", &line[4], None).unwrap();
            pack(&repo);
            if file {
                let path = object_file(&repo, tip);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, &wrong).unwrap();
            } else {
                packs::set_bytes(repo.path(), tip, &wrong);
                let path = object_file(&repo, tip);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, &bytes).unwrap();
            }
            let repo = fresh(&repo);
            let report = repo.verify(None).unwrap();
            let lost = (&report.missing, &report.damaged);
            assert_eq!(lost, (&vec![], &vec![]), "{what}");
            assert_eq!((report.intact, report.files.len()), (5, 1), "{what}");
            assert_eq!(asked(&repo), expected, "{what}");
            let copy = repo.clone_to(tmp.path("copy")).unwrap();
            let pushed = Repository::init(tmp.path("pushed")).unwrap();
            repo.push(&pushed, "main").unwrap();
            for copy in [copy, pushed] {
                assert_eq!(asked(&copy), expected, "{what}");
                assert_eq!(copy.verify(None).unwrap().intact, 5, "{what}");
                std::fs::remove_dir_all(copy.path()).unwrap();
            }
        }
    }
}

#[test]
fn writers_stop_at_the_first_stored_commit_and_repair_goes_on() {
    let tmp = TempDir::new("holes");
    let line = history(5, 8);
    let repo = Repository::init(tmp.path("repo")).unwrap();
    let tip = repo.publish("main", &line[7], None).unwrap();
    let intact = repo.clone_to(tmp.path("intact")).unwrap();
    let hole = line[3].commit_id();
    packs::remove(repo.path(), hole);
    repo.store(&line[7]).unwrap();
    intact.push(&repo, "main").unwrap();
    repo.fetch(&intact, "main").unwrap();
    assert_eq!(repo.verify(None).unwrap().missing, [hole]);
    assert_eq!(repo.verify(Some(line[2].commit_id())).unwrap().intact, 3);
    let nowhere = Graph::directed().commit("nowhere").commit_id();
    let report = repo.verify(Some(nowhere)).unwrap();
    assert_eq!((report.missing, report.refs), (vec![nowhere], vec![]));

    // An error of the function ends the check.
    let stop = |n: usize| {
        if n == 2 {
            Err(Error::CommitNotFound(n.to_string()))
        } else {
            Ok(())
        }
    };
    assert!(matches!(repo.verify_with(None, stop), Err(Error::CommitNotFound(n)) if n == "2"));

    // A repair waits for a collection, and one that nobody ends keeps it out.
    std::fs::write(repo.path().join("gc.lock"), "").unwrap();
    let hasty = fresh(&repo).with_lock_timeout(Duration::from_millis(50));
    assert!(matches!(hasty.repair(&intact), Err(Error::Locked { .. })));
    std::fs::remove_file(repo.path().join("gc.lock")).unwrap();
    assert_eq!(repo.repair(&intact).unwrap().mended, [hole]);
    assert_eq!(
        fresh(&repo).checkout("main").unwrap().commit_id(),
        tip.commit_id()
    );
    collect(&repo).unwrap();

    // The same if the tip is in a pack, and without what is below it.
    for name in ["store", "fetch", "update_ref", "push"] {
        let repo = intact.clone_to(tmp.path(name)).unwrap();
        pack(&repo);
        let (tip, below) = (line[7].clone(), line[6].commit_id());
        packs::remove(repo.path(), below);
        let next = grow(&tip, "next");
        intact.publish("next", &next, None).unwrap();
        let (handle, source) = (fresh(&repo), fresh(&intact));
        in_time(name, move || match name {
            "store" => handle.store(&tip).map(drop),
            "fetch" => handle.fetch(&source, "main").map(drop),
            "update_ref" => handle.update_ref("main", None, Some(tip.commit_id())),
            _ => {
                let server = RepositoryServer::start(handle, "127.0.0.1:0", None).unwrap();
                let remote = RemoteRepository::new(&server.url()).unwrap();
                source.update_ref("main", Some(next.commit_id()), Some(tip.commit_id()))?;
                source.push(&remote, "main").map(drop)
            }
        })
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        if name == "push" {
            intact
                .update_ref("main", Some(line[7].commit_id()), Some(next_id(&line[7])))
                .unwrap();
        }
        intact
            .update_ref("next", None, Some(next_id(&line[7])))
            .unwrap();
        assert_eq!(
            repo.verify(Some(line[7].commit_id())).unwrap().missing,
            [below]
        );
        assert_eq!(repo.repair(&intact).unwrap().left.missing, []);
    }
}

fn next_id(tip: &Snapshot) -> CommitId {
    grow(tip, "next").commit_id()
}

/// What `f` returns, on a thread of its own. Fails if it does not end: the limit is far above what
/// anything here takes.
fn in_time<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (send, receive) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || send.send(f()));
    match receive.recv_timeout(Duration::from_secs(60)) {
        Ok(out) => out,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("{what} does not end"),
        Err(_) => panic!(
            "{what}: {:?}",
            thread.join().unwrap_err().downcast_ref::<String>()
        ),
    }
}

/// Runs this program again with a library that packs after every write, and all of its tests but this one:
/// everything has to hold with packs, too.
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

/// Packs without a minimum age.
fn pack(repo: &Repository) -> PackReport {
    repo.pack(&PackOptions::new().with_min_age(Duration::ZERO))
        .unwrap()
}

/// Runs `write` so that single commits stay in files of their own, also where `everything_holds_with_packs`
/// packs after every write: that leaves a repository alone whose `gc.lock` somebody holds.
fn loose<T>(repo: &Repository, write: impl FnOnce() -> T) -> T {
    let lock = repo.path().join("gc.lock");
    std::fs::write(&lock, "").unwrap();
    let written = write();
    std::fs::remove_file(lock).unwrap();
    written
}

/// `n` commits in a row.
fn line(n: usize) -> Vec<Snapshot> {
    let mut line = vec![Graph::directed().commit("root")];
    while line.len() < n {
        line.push(grow(&line[line.len() - 1], &format!("node {}", line.len())));
    }
    line
}

fn only_pack(repo: &Repository) -> (PathBuf, Vec<u8>) {
    let [pack] = &packs::packs(repo.path())[..] else {
        panic!("one pack");
    };
    (pack.clone(), std::fs::read(pack).unwrap())
}

#[test]
fn packs_are_what_the_format_says() {
    assert_eq!(
        packs::sha256(b"abc")[..4],
        [0xba, 0x78, 0x16, 0xbf],
        "the example of the standard"
    );
    let tmp = TempDir::new("pack-format");
    let mut rng = Rng::new(0x9ac);
    let made = merged_history(&mut rng, 40);
    let tip = &made[made.len() - 1].version;
    let repo = Repository::init(tmp.path("r")).unwrap();
    repo.publish("main", tip, None).unwrap();
    let ids = stored(&repo);
    let before: BTreeMap<CommitId, Vec<u8>> =
        ids.iter().map(|&id| (id, object(&repo, id))).collect();
    // (Whole seconds, which every file system keeps.)
    let hours_ago = SystemTime::now() - Duration::from_secs(7200);
    for &id in &ids {
        packs::set_time(repo.path(), id, hours_ago);
    }
    // Nothing is old enough.
    let day = PackOptions::new().with_min_age(Duration::from_secs(86400));
    if !packs::packs(repo.path()).is_empty() {
        return; // The switch has packed them.
    }
    assert_eq!(repo.pack(&day).unwrap(), PackReport::default());
    assert!(!repo.path().join("packs").exists());
    let marker = || std::fs::read_to_string(repo.path().join("CHRONOGRAPH-REPOSITORY")).unwrap();
    assert_eq!(marker(), "chronograph repository, format 1\n");
    let times: Vec<_> = files(&repo.path().join("objects"))
        .into_values()
        .map(|f| f.1)
        .collect();
    let report = repo.pack(&PackOptions::new()).unwrap();
    assert_eq!(
        (report.packed, report.joined, report.packs),
        (ids.len(), 0, 1)
    );
    // An older version refuses this instead of missing commits.
    assert_eq!(marker(), "chronograph repository, format 2\n");
    assert!(files(&repo.path().join("objects")).is_empty());
    let objects = packs::read(&only_pack(&repo).1);
    let mut earlier = BTreeSet::new();
    for packed in &objects {
        assert_eq!(packed.bytes, before[&packed.id]);
        assert_eq!(packs::sha256(&packed.bytes), *packed.id.as_bytes());
        let links = made.iter().find(|m| m.id() == packed.id).unwrap().links();
        assert!(links.into_iter().all(|v| earlier.contains(&made[v].id())));
        earlier.insert(packed.id);
        let time = UNIX_EPOCH + Duration::from_nanos(packed.time);
        assert!(times.contains(&time), "{time:?}");
    }
    assert_eq!(earlier, ids);
    // The writer of this file and the one of the library agree, and so do the readers.
    let (path, bytes) = only_pack(&repo);
    assert_eq!(packs::write(&objects), bytes);
    let mut newest_first = objects;
    newest_first.reverse();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(
        path.with_file_name(format!("{:032x}.pack", 7)),
        packs::write(&newest_first),
    )
    .unwrap();
    assert_eq!(
        fresh(&repo).checkout("main").unwrap().to_bytes(),
        tip.to_bytes()
    );
    // A pack of a version to come.
    let (path, mut bytes) = only_pack(&repo);
    bytes[8] = 2;
    let end = bytes.len() - 40;
    let index = u64::from_le_bytes(bytes[end - 16..end - 8].try_into().unwrap()) as usize;
    let sum = packs::sha256(&[&bytes[..10], &bytes[index..end]].concat());
    bytes[end..end + 32].copy_from_slice(&sum);
    std::fs::write(path, bytes).unwrap();
    let error = fresh(&repo).checkout("main").unwrap_err().to_string();
    assert!(error.contains("unsupported pack format"), "{error}");
}

/// Writers of single commits that pack now and then: the number of packs stays logarithmic, nothing is
/// copied often, and a handle that was opened before the first pack reads everything.
#[test]
fn packs_stay_few_and_a_handle_notices_new_ones() {
    let tmp = TempDir::new("pack-joins");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let old = fresh(&repo);
    let line = line(300);
    let mut rng = Rng::new(0x10);
    let (mut stored, mut written) = (0, 0);
    while stored < line.len() {
        stored = (stored + 1 + rng.below(6) as usize).min(line.len());
        repo.store(&line[stored - 1]).unwrap();
        let before: Vec<PathBuf> = packs::packs(repo.path());
        let report = pack(&repo);
        let now = packs::packs(repo.path());
        assert_eq!(report.packs, now.len());
        let sizes = now
            .iter()
            .map(|pack| packs::read(&std::fs::read(pack).unwrap()).len());
        let mut sizes: Vec<usize> = sizes.collect();
        let new = now.iter().filter(|pack| !before.contains(pack));
        written += new
            .map(|p| packs::read(&std::fs::read(p).unwrap()).len())
            .sum::<usize>();
        sizes.sort_unstable();
        assert_eq!(sizes.iter().sum::<usize>(), stored);
        for i in 0..sizes.len() {
            assert!(sizes[i] > sizes[..i].iter().sum(), "{sizes:?}");
        }
        let limit = 2 * (stored.ilog2() as usize + 1);
        assert!(now.len() <= limit, "{sizes:?}");
        let tip = line[stored - 1].commit_id();
        assert_eq!(old.log(tip).unwrap().len(), stored);
        if rng.below(4) == 0 {
            old.forget();
            assert_eq!(
                old.load(tip).unwrap().to_bytes(),
                line[stored - 1].to_bytes()
            );
        }
    }
    assert!(written <= line.len() * 10, "{written}");
}

/// When no pack can be written, as on a full disk, a collection has deleted before what needs no space.
#[test]
fn a_collection_that_cannot_write_a_pack_frees_what_it_can() {
    let tmp = TempDir::new("gc-full");
    let repo = Repository::init(tmp.path("repo")).unwrap();
    let line = line(3);
    // (Garbage beside what stays in one pack, and files that can be deleted without a new one.)
    loose(&repo, || {
        repo.publish("main", &line[2], None).unwrap();
        repo.store(&grow(&line[0], "in the pack")).unwrap();
    });
    pack(&repo);
    loose(&repo, || {
        for n in 0..12 {
            repo.store(&grow(&line[0], &format!("trial {n}"))).unwrap();
        }
    });
    let dir = repo.path().join("packs");
    closed(&dir, true);
    if std::fs::write(dir.join("probe"), "").is_ok() {
        return closed(&dir, false); // This user may do everything.
    }
    let failed = repo.gc(&GcOptions::new().with_min_age(Duration::ZERO));
    let left = files(&repo.path().join("objects"));
    closed(&dir, false);
    assert_eq!(packs::packs(repo.path()).len(), 1);
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    assert!(left.is_empty(), "{:?}", left.keys());
    let report = repo.gc(&GcOptions::new().with_min_age(Duration::ZERO));
    let report = report.unwrap();
    assert_eq!((report.reachable, report.removed.len()), (3, 1));
}

/// What no ref reaches can keep a collection from its work, and only a look at all commits names it. One damaged
/// ref hides neither the others nor what is wrong with their histories.
#[test]
fn a_check_names_damaged_refs_and_damage_that_no_ref_reaches() {
    let tmp = TempDir::new("verify-all");
    let repo = Repository::init(tmp.path("repo")).unwrap();
    let line = line(2);
    repo.publish("main", &line[1], None).unwrap();
    let lost = repo.store(&grow(&line[0], "lost")).unwrap();
    packs::set_bytes(repo.path(), lost, b"damaged");
    let repo = fresh(&repo);
    assert!(repo.verify(None).unwrap().is_ok());
    let report = repo.verify_all().unwrap();
    assert_eq!((report.intact, report.damaged[0].0), (2, lost));
    assert!(!report.is_ok() && report.refs.is_empty());
    let failed = repo.gc(&GcOptions::new()).unwrap_err().to_string();
    assert!(
        failed.contains(&lost.to_string()) && failed.contains("no ref"),
        "{failed}"
    );

    for name in ["a", "z"] {
        std::fs::write(repo.path().join("refs").join(name), "nothing").unwrap();
    }
    let report = repo.verify(None).unwrap();
    let names: Vec<&str> = report.damaged_refs.iter().map(|r| &*r.0).collect();
    assert_eq!(
        (names, report.intact, report.is_ok()),
        (vec!["a", "z"], 2, false)
    );
    assert_eq!(repo.repair_from(&line[1]).unwrap().left, report);
    assert!(repo.gc(&GcOptions::new()).is_err());
}

/// A commit that was stored while a clock was ahead is young until then, but not in a pack that is new.
#[test]
fn a_time_in_the_future_ends_with_the_next_pack() {
    let tmp = TempDir::new("pack-future");
    let repo = Repository::init(tmp.path("repo")).unwrap();
    let line = line(2);
    let id = line[0].commit_id();
    // (A file, so that `pack` has something to write.)
    loose(&repo, || repo.publish("main", &line[0], None)).unwrap();
    let year = Duration::from_secs(365 * 24 * 3600);
    let future = SystemTime::now() + year;
    packs::set_time(repo.path(), id, future);
    let times = || -> Vec<u64> {
        let objects = packs::read(&only_pack(&repo).1);
        objects.iter().map(|object| object.time).collect()
    };
    let is_past = |time: &u64| UNIX_EPOCH + Duration::from_nanos(*time) <= SystemTime::now();
    pack(&repo);
    assert!(times().iter().all(is_past));
    // The same for a time that is in a pack already.
    packs::set_time(repo.path(), id, future);
    loose(&repo, || repo.store(&line[1])).unwrap();
    pack(&repo);
    assert!(times().len() == 2 && times().iter().all(is_past));
    // The marker of format 1 would let versions in that know no packs.
    std::fs::remove_file(repo.path().join("CHRONOGRAPH-REPOSITORY")).unwrap();
    Repository::init(repo.path()).unwrap();
    let marker = std::fs::read_to_string(repo.path().join("CHRONOGRAPH-REPOSITORY")).unwrap();
    assert!(marker.contains("format 2"), "{marker}");
}

/// Packs only save time where many commits are stored at once, so that works without the right to write them.
#[test]
fn many_commits_are_stored_without_the_right_to_write_packs() {
    let tmp = TempDir::new("pack-denied");
    let line = line(100);
    let source = Repository::init(tmp.path("source")).unwrap();
    source.publish("main", &line[99], None).unwrap();
    let repo = Repository::init(tmp.path("repo")).unwrap();
    let dir = repo.path().join("packs");
    std::fs::create_dir(&dir).unwrap();
    closed(&dir, true);
    if std::fs::write(dir.join("probe"), "").is_ok() {
        return closed(&dir, false); // This user may do everything.
    }
    // (The number of files is the point here, so nothing may pack them.)
    std::fs::write(repo.path().join("gc.lock"), "").unwrap();
    let published = repo.publish("main", &line[69], None);
    let pulled = repo.pull(&source, "main");
    let served = RepositoryServer::start(fresh(&repo), "127.0.0.1:0", None).unwrap();
    let remote = RemoteRepository::new(&served.url()).unwrap();
    let mut other = line[99].clone();
    for n in 0..70 {
        other = grow(&other, &format!("other {n}"));
    }
    source.publish("other", &other, None).unwrap();
    let pushed = source.push(&remote, "other");
    served.stop();
    std::fs::remove_file(repo.path().join("gc.lock")).unwrap();
    closed(&dir, false);
    published.unwrap();
    pulled.unwrap();
    pushed.unwrap();
    assert_eq!(packs::packs(repo.path()), [] as [PathBuf; 0]);
    assert_eq!(files(&repo.path().join("objects")).len(), 170);
    assert!(fresh(&repo).verify(None).unwrap().is_ok());
}

/// The end of a pack lists what is in it. Without it the pack is damaged: a report, and not an error, and a
/// repair puts everything back.
#[test]
fn a_pack_that_ends_early_is_damage_for_a_check() {
    let tmp = TempDir::new("pack-early-end");
    let repo = Repository::init(tmp.path("repo")).unwrap();
    let line = line(8);
    repo.publish("main", &line[7], None).unwrap();
    pack(&repo);
    let (path, bytes) = only_pack(&repo);
    // A handle that has read the index finds the end of the file where an object should be.
    let old = fresh(&repo);
    assert_eq!(old.log(line[7].commit_id()).unwrap().len(), 8);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_len(bytes.len() as u64 / 3).unwrap();
    drop(file);
    for repo in [old, fresh(&repo)] {
        let report = repo.verify(None).unwrap();
        assert!(!report.is_ok(), "{report:?}");
        assert_eq!(report.refs.len(), 1, "{report:?}");
    }
    let report = fresh(&repo).repair_from(&line[7]).unwrap();
    assert!(report.left.is_ok(), "{report:?}");
    assert_eq!(fresh(&repo).log(line[7].commit_id()).unwrap().len(), 8);
}

/// A repair lists what is lost and stores it as a transfer does: many commits in one pack.
#[test]
fn a_lost_pack_is_put_back_as_a_pack() {
    let tmp = TempDir::new("repair-bulk");
    let line = line(200);
    let tip = &line[199];
    let id = |n: usize| line[n].commit_id();
    let source = Repository::init(tmp.path("source")).unwrap();
    source.publish("main", tip, None).unwrap();
    pack(&source);
    let new = |name: &str| {
        let repo = source.clone_to(tmp.path(name)).unwrap();
        pack(&repo);
        repo
    };
    let all: BTreeSet<CommitId> = (0..200).map(id).collect();
    let check = |repo: &Repository, mended: &[CommitId], expected: &BTreeSet<CommitId>| {
        assert_eq!(&mended.iter().copied().collect::<BTreeSet<_>>(), expected);
        assert!(fresh(repo).verify(None).unwrap().is_ok());
        let loose = files(&repo.path().join("objects")).len();
        assert!(packs::packs(repo.path()).len() <= 2 && loose == 0);
    };

    let without = |repo: &Repository, keep: &dyn Fn(CommitId) -> bool| {
        let (file, bytes) = only_pack(repo);
        let mut objects = packs::read(&bytes);
        objects.retain(|object| keep(object.id));
        std::fs::write(file, packs::write(&objects)).unwrap();
    };

    let served = RepositoryServer::start(fresh(&source), "127.0.0.1:0", None).unwrap();
    let remote = RemoteRepository::new(&served.url()).unwrap();
    for way in 0..3 {
        let repo = new(&format!("whole {way}"));
        std::fs::remove_file(only_pack(&repo).0).unwrap();
        let report = match way {
            0 => repo.repair(&source),
            1 => repo.repair(&remote),
            _ => repo.repair_from(tip),
        };
        check(&repo, &report.unwrap().mended, &all);
    }
    served.stop();

    // Between those that are lost, others are intact or damaged.
    let repo = new("holes");
    let lost = |id: CommitId| (0..200).position(|n| line[n].commit_id() == id).unwrap() % 3 != 0;
    let expected: BTreeSet<_> = all.iter().copied().filter(|&id| lost(id)).collect();
    without(&repo, &|id| !lost(id));
    let report = repo.repair(&source).unwrap();
    check(&repo, &report.mended, &expected);

    // What the source has lost as well stays lost, and only that.
    let holed = new("holed source");
    without(&holed, &|other| other != id(100));
    let repo = new("above a hole");
    std::fs::remove_file(only_pack(&repo).0).unwrap();
    let report = repo.repair(&fresh(&holed)).unwrap();
    assert_eq!(report.mended.len(), 99);
    assert_eq!(report.left.missing, [id(100)]);
    // (The commits below come to light with it.)
    let report = repo.repair(&source).unwrap();
    assert_eq!(report.mended.len(), 101);
    assert!(fresh(&repo).verify(None).unwrap().is_ok());
}

/// From 64 commits on, everything that stores a history writes one pack.
#[test]
fn many_commits_at_once_are_one_pack() {
    let tmp = TempDir::new("pack-bulk");
    if std::env::var_os("CHRONOGRAPH_TEST_PACKS").is_some() {
        return;
    }
    for n in [63, 64, 200] {
        let dir = |name: &str| tmp.path(&format!("{name} {n}"));
        let line = line(n);
        let tip = line[n - 1].clone();
        let origin = Repository::init(dir("origin")).unwrap();
        origin.publish("main", &tip, None).unwrap();
        let fetched = Repository::init(dir("fetched")).unwrap();
        fetched.pull(&origin, "main").unwrap();
        let cloned = origin.clone_to(dir("cloned")).unwrap();
        let served = Repository::init(dir("served")).unwrap();
        let server = RepositoryServer::start(fresh(&served), "127.0.0.1:0", None).unwrap();
        let remote = RemoteRepository::new(&server.url()).unwrap();
        origin.push(&remote, "main").unwrap();
        server.stop();
        for repo in [&origin, &fetched, &cloned, &served] {
            let packed = packs::packs(repo.path());
            let loose = files(&repo.path().join("objects")).len();
            // (A server gets a long history in several requests, each of which it answers.)
            let what = format!("{:?}: {loose} files", repo.path());
            // What a ref is about to get is stored once more, so that it is young: the newest commit.
            assert_eq!((loose <= 1, !packed.is_empty()), (n > 63, n > 63), "{what}");
            assert!(packed.len() <= if n > 63 { 1 } else { 0 }, "{packed:?}");
            assert_eq!(stored(repo).len(), n);
            assert_eq!(
                fresh(repo).checkout("main").unwrap().to_bytes(),
                tip.to_bytes()
            );
            // The rest is stored as before.
            let next = grow(&tip, "next");
            repo.publish("main", &next, Some(tip.commit_id())).unwrap();
            assert_eq!(packs::packs(repo.path()), packed);
        }

        // A batch whose answer was lost is sent again: no commit gets a file for that.
        if n > 63 {
            let twice = Repository::init(dir("twice")).unwrap();
            let ids: Vec<CommitId> = line.iter().map(Snapshot::commit_id).collect();
            let objects: Vec<_> = ids.iter().map(|&id| (id, object(&origin, id))).collect();
            twice.remote_write(&objects).unwrap();
            assert_eq!(files(&twice.path().join("objects")).len(), 0);
            for _ in 0..2 {
                twice.remote_write(&objects).unwrap();
                assert!(files(&twice.path().join("objects")).len() <= 1);
                assert_eq!(packs::packs(twice.path()).len(), 1);
            }
            // The one that is as young as the batch keeps the others.
            for id in &ids[..n - 1] {
                packs::set_time(twice.path(), *id, UNIX_EPOCH);
            }
            assert_eq!(twice.gc(&GcOptions::new()).unwrap().removed, []);
        }
    }
}

/// A clone copies a history once, however many refs point into it, and does not write a file for each of them.
#[test]
fn a_clone_writes_no_file_for_each_ref() {
    if std::env::var_os("CHRONOGRAPH_TEST_PACKS").is_some() {
        return;
    }
    let tmp = TempDir::new("pack-refs");
    let line = line(200);
    let origin = Repository::init(tmp.path("origin")).unwrap();
    // The refs are copied in the order of their names, the newest commit first.
    for (i, commit) in line.iter().rev().enumerate() {
        let name = format!("r{i:03}");
        origin.publish(&name, commit, None).unwrap();
    }
    let loose = |repo: &Repository| files(&repo.path().join("objects")).len();
    let cloned = origin.clone_to(tmp.path("cloned")).unwrap();
    assert!(loose(&cloned) <= 1, "{} files", loose(&cloned));
    assert_eq!(packs::packs(cloned.path()).len(), 1);
    assert_eq!(cloned.refs().unwrap(), origin.refs().unwrap());
    assert_eq!(cloned.gc(&GcOptions::new()).unwrap().removed, []);

    // What was there before the copy counts as stored now all the same.
    let kept = Repository::init(tmp.path("kept")).unwrap();
    let tip = line[199].commit_id();
    kept.store(&line[199]).unwrap();
    packs::set_time(kept.path(), tip, UNIX_EPOCH);
    kept.fetch(&origin, "r000").unwrap();
    assert_eq!(kept.gc(&GcOptions::new()).unwrap().removed, []);
    assert_eq!(stored(&kept).len(), 200);
}

/// A pack that nobody may read, one of a later version, and one that is a link to nothing: every function
/// that has to look into it says so, and none says that the commit is not there or looks for ever.
#[test]
fn packs_that_cannot_be_read_are_errors() {
    let tmp = TempDir::new("pack-unreadable");
    let line = line(3);
    let (id, below) = (line[2].commit_id(), line[1].commit_id());
    for case in ["later version", "no right", "link to nothing"] {
        if case != "later version" && !cfg!(unix) {
            continue;
        }
        let repo = Repository::init(tmp.path(case)).unwrap();
        repo.publish("main", &line[2], None).unwrap();
        pack(&repo);
        let (path, mut bytes) = only_pack(&repo);
        match case {
            "later version" => {
                bytes[8] = 2;
                let end = bytes.len() - 56;
                let index = u64::from_le_bytes(bytes[end..end + 8].try_into().unwrap()) as usize;
                let sum = packs::sha256(&[&bytes[..10], &bytes[index..end + 16]].concat());
                bytes[end + 16..end + 48].copy_from_slice(&sum);
                std::fs::write(&path, bytes).unwrap();
            }
            "no right" => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let none = std::fs::Permissions::from_mode(0o0);
                    std::fs::set_permissions(&path, none).unwrap();
                }
                if std::fs::read(&path).is_ok() {
                    continue; // A superuser may do everything.
                }
            }
            _ => {
                std::fs::remove_file(&path).unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink(tmp.path("not mounted"), &path).unwrap();
            }
        }
        type Ask = fn(&Repository, CommitId, CommitId) -> Result<(), Error>;
        let asks: [(&str, Ask); 6] = [
            ("load", |r, id, _| r.load(id).map(drop)),
            ("try_contains", |r, id, _| r.try_contains(id).map(drop)),
            ("update_ref", |r, id, below| {
                r.update_ref("main", Some(below), Some(id))
            }),
            ("log", |r, id, _| r.log(id).map(drop)),
            ("verify", |r, _, _| r.verify(None).map(drop)),
            ("gc", |r, _, _| r.gc(&GcOptions::new()).map(drop)),
        ];
        for (name, ask) in asks {
            let handle = fresh(&repo);
            let what = format!("{case}, {name}");
            match in_time(&what, move || ask(&handle, id, below)) {
                Err(Error::Io { path: named, .. }) => {
                    let named = Path::new(&named).file_name();
                    assert_eq!(named, path.file_name(), "{what}");
                }
                other => panic!("{what}: {other:?}"),
            }
        }
        assert!(!fresh(&repo).contains(id));
    }
}

/// A pack that is cut anywhere, or has wrong bytes: what is left of it is found, everything else is
/// reported, and a repair makes it whole again.
#[test]
fn damaged_and_cut_packs_are_read_as_far_as_they_go_and_mended() {
    let tmp = TempDir::new("pack-damage");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let line = line(7);
    let tip = repo.publish("main", &line[6], None).unwrap();
    let source = repo.clone_to(tmp.path("source")).unwrap();
    let empty = Repository::init(tmp.path("empty")).unwrap();
    pack(&repo);
    let (path, whole) = only_pack(&repo);
    let objects = packs::read(&whole);
    let mut ends = vec![10];
    for object in &objects {
        ends.push(ends[ends.len() - 1] + 48 + object.bytes.len());
    }
    let index = ends[ends.len() - 1];
    let mut rng = Rng::new(0xc07);
    let mut names = 0;
    // What is wrong, the bytes, and the objects that must be found.
    let mut cases: Vec<(String, Vec<u8>, BTreeSet<CommitId>)> = Vec::new();
    for cut in (0..whole.len()).step_by(if cfg!(debug_assertions) { 7 } else { 1 }) {
        let left = objects
            .iter()
            .zip(&ends[1..])
            .filter(|(_, end)| **end <= cut);
        let left = left.map(|(object, _)| object.id).collect();
        cases.push((format!("cut at {cut}"), whole[..cut].to_vec(), left));
    }
    for _ in 0..200 {
        let mut bytes = whole.clone();
        let mut places: Vec<usize> = Vec::new();
        for _ in 0..1 + rng.below(3) {
            let at = rng.below(whole.len() as u64) as usize;
            // (A second change of the same byte could undo the first.)
            if !places.contains(&at) {
                bytes[at] ^= 1 << rng.below(8);
                places.push(at);
            }
        }
        // Without an intact index, the end of an object is where its length says or the next one begins, and
        // that of the last one where the end of the file says.
        let intact = |part: std::ops::Range<usize>| !places.iter().any(|at| part.contains(at));
        let indexed = intact(0..10) && intact(index..whole.len());
        let tail = whole.len() - 64;
        let left = objects.iter().zip(&ends).filter(|(object, begin)| {
            let (from, to) = (**begin, **begin + 48 + object.bytes.len());
            let next = match to == index {
                true => intact(tail..tail + 8) && intact(tail + 48..whole.len()),
                false => intact(to + 48..to + 56),
            };
            intact(from + 48..to) && (indexed || intact(from + 40..from + 48) || next)
        });
        let left = left.map(|(object, _)| object.id).collect();
        cases.push((format!("bits at {places:?}"), bytes, left));
    }
    // Whatever the end says, the objects are there. (Not even where one of them ends is a place to stop.)
    let all: BTreeSet<CommitId> = objects.iter().map(|object| object.id).collect();
    let tail = whole.len() - 56;
    for bit in 0..56 * 8 {
        let mut bytes = whole.clone();
        bytes[tail + bit / 8] ^= 1 << (bit % 8);
        cases.push((format!("bit {bit} of the end"), bytes, all.clone()));
    }
    for at in &ends[..objects.len()] {
        let mut bytes = whole.clone();
        bytes[tail..tail + 8].copy_from_slice(&(*at as u64).to_le_bytes());
        cases.push((format!("an index at {at}"), bytes, all.clone()));
    }
    for (what, bytes, left) in cases {
        for pack in packs::packs(repo.path()) {
            std::fs::remove_file(pack).unwrap();
        }
        files(&repo.path().join("objects"))
            .into_keys()
            .for_each(|file| std::fs::remove_file(file).unwrap());
        names += 1;
        let path = path.with_file_name(format!("{names:032x}.pack"));
        std::fs::write(&path, &bytes).unwrap();
        let handle = fresh(&repo);
        for version in &line {
            let history = version.commit_id();
            let whole = line.iter().take(version.depth() as usize + 1);
            let whole = whole.map(Snapshot::commit_id).all(|id| left.contains(&id));
            assert_eq!(handle.load(history).is_ok(), whole, "{what}: {history}");
        }
        let report = handle.verify(None).unwrap();
        let reached = line
            .iter()
            .rev()
            .take_while(|v| left.contains(&v.commit_id()));
        assert_eq!(report.intact, reached.count(), "{what}: {report:?}");
        assert!(!report.is_ok(), "{what}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{what}");
        if left.len() == line.len() {
            // Nothing is lost, so nobody else is needed.
            let name = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(report.files[0].0, format!("packs/{name}"));
            let report = handle.repair(&empty).unwrap();
            assert_eq!(
                (report.files.len(), report.left.is_ok()),
                (1, true),
                "{what}: {report:?}"
            );
        } else {
            // Packing and collecting leave what they cannot read.
            assert!(
                handle
                    .gc(&GcOptions::new().with_min_age(Duration::ZERO))
                    .is_err()
            );
            pack(&handle);
            let after = fresh(&repo).verify(None).unwrap();
            assert_eq!(after.intact, report.intact, "{what}");
            // A repair without a good source loses nothing of what is still there.
            handle.repair(&empty).unwrap();
            for id in &left {
                let found = fresh(&repo).verify(Some(*id)).unwrap();
                let damaged = found.damaged.iter().any(|(d, _)| d == id);
                assert!(!damaged && !found.missing.contains(id), "{what}: {id}");
            }
            let report = handle.repair(&source).unwrap();
            assert!(report.left.is_ok(), "{what}: {report:?}");
        }
        assert!(
            !path.exists() || std::fs::read(&path).unwrap() == bytes,
            "{what}"
        );
        assert_eq!(
            fresh(&repo).load(tip.commit_id()).unwrap().to_bytes(),
            tip.to_bytes()
        );
        // What is left of a damaged object can have an ID of its own, as garbage.
        let ids: BTreeSet<CommitId> = line.iter().map(Snapshot::commit_id).collect();
        let removed = collect(&handle).unwrap().removed;
        assert!(removed.iter().all(|id| !ids.contains(id)), "{what}");
        assert_eq!(stored(&repo), ids, "{what}");
        for id in ids {
            assert_eq!(packs::sha256(&object(&repo, id)), *id.as_bytes(), "{what}");
        }
        assert!(handle.verify(None).unwrap().is_ok(), "{what}");
    }
}

/// Several processes that store, pack and collect at once. (On Windows nobody can delete what another one
/// has open, so this has to run there, too.)
#[test]
fn processes_store_pack_and_collect_at_once() {
    const ROLE: &str = "CHRONOGRAPH_TEST_PACK_ROLE";
    const PLACE: &str = "CHRONOGRAPH_TEST_PACK_PLACE";
    let name = "processes_store_pack_and_collect_at_once";
    let rounds = 30;
    if let Ok(role) = std::env::var(ROLE) {
        let place = PathBuf::from(std::env::var(PLACE).unwrap());
        let open = || {
            Repository::open(place.join("r"))
                .unwrap()
                .with_lock_timeout(Duration::from_secs(120))
        };
        let repo = open();
        let done = || place.join("done").exists();
        let again_and_again = |run: &dyn Fn()| {
            while !done() {
                run();
                std::thread::sleep(PAUSE);
            }
        };
        match role.as_str() {
            "pack" => again_and_again(&|| {
                pack(&repo);
            }),
            "collect" => again_and_again(&|| {
                collect(&repo).unwrap();
            }),
            "read" => {
                while !done() {
                    for repo in [&repo, &open()] {
                        repo.forget();
                        for (_, id) in repo.refs().unwrap() {
                            match repo.load(id) {
                                // Its ref has gone since, and a collection has taken it.
                                Err(Error::CommitNotFound(_))
                                    if !repo.refs().unwrap().iter().any(|r| r.1 == id) => {}
                                loaded => drop(loaded.unwrap()),
                            }
                        }
                    }
                }
            }
            writer => {
                for round in 0..rounds {
                    count(&repo, "counter");
                    // A long history, which is a pack of its own, comes and goes.
                    let own = Graph::directed().commit(&format!("{writer} {round}"));
                    let own = (0..70).fold(own, |tip, i| grow(&tip, &format!("{i}")));
                    let kept = repo.publish(writer, &own, None).unwrap();
                    assert_eq!(fresh(&repo).load(kept.commit_id()).unwrap().depth(), 70);
                    repo.update_ref(writer, None, Some(kept.commit_id()))
                        .unwrap();
                }
            }
        }
        return;
    }
    let tmp = TempDir::new("pack-processes");
    let repo = Repository::init(tmp.path("r")).unwrap();
    let start = |role: &str| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--nocapture"])
            .env(ROLE, role)
            .env(PLACE, &tmp.0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let others = ["pack", "collect", "read"].map(start);
    let writers = ["one", "two"].map(start);
    let outputs = writers.map(|child| child.wait_with_output().unwrap());
    std::fs::write(tmp.path("done"), "").unwrap();
    for output in outputs
        .into_iter()
        .chain(others.map(|child| child.wait_with_output().unwrap()))
    {
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
    }
    pack(&repo);
    let last = collect(&repo).unwrap();
    assert_eq!((last.reachable, last.recent), (2 * rounds, 0));
    assert_eq!(
        counter(&fresh(&repo).checkout("counter").unwrap()),
        2 * rounds as i64
    );
    assert_eq!(stored(&repo).len(), 2 * rounds);
    assert!(repo.verify(None).unwrap().is_ok());
    assert!(!repo.path().join("gc.lock").exists());
}

/// The example in `docs/format.md` ("Packs"), read by the reader of these tests and by the library.
#[test]
fn the_pack_of_the_documentation() {
    let docs = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs"));
    if !docs.is_dir() {
        return; // The published crate has no documentation beside it.
    }
    let page = std::fs::read_to_string(docs.join("format.md")).unwrap();
    let block = page.split("```text").find(|b| b.contains("\"CHRPACK\""));
    let block = block.unwrap().split("```").next().unwrap();
    let is_byte = |word: &&str| word.len() == 2 && word.bytes().all(|b| b.is_ascii_hexdigit());
    let bytes: Vec<u8> = block
        .lines()
        .flat_map(|line| line.split(' ').take_while(is_byte))
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect();

    let mut graph = Graph::directed();
    graph.add_node("a").unwrap();
    let root = graph.commit("one");
    let mut graph = root.branch();
    graph.add_node("b").unwrap();
    let tip = graph.commit("two");
    let objects = packs::read(&bytes);
    let ids: Vec<CommitId> = objects.iter().map(|object| object.id).collect();
    assert_eq!(ids, [root.commit_id(), tip.commit_id()]);
    assert_eq!(packs::write(&objects), bytes);

    let tmp = TempDir::new("pack-doc");
    let repo = Repository::init(tmp.path("repo")).unwrap();
    std::fs::create_dir(repo.path().join("packs")).unwrap();
    let name = format!("{:032x}.pack", 1);
    std::fs::write(repo.path().join("packs").join(name), &bytes).unwrap();
    assert_eq!(repo.load(ids[1]).unwrap().to_bytes(), tip.to_bytes());
    assert!(repo.verify(Some(ids[1])).unwrap().is_ok());
}
