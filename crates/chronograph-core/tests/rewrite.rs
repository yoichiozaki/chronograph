//! Rebase, amend and revert: replayed histories keep messages, timestamps and merge records,
//! corrections reach every later version, the original history stays intact, conflicts name the
//! commit that does not apply, and `revert` undoes the commits a merge brought in (a property
//! test on random histories with merges compares it with `apply_diff(diff(commit, parent))`).

mod common;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;

use chronograph_core::{
    Conflict, Error, Graph, GraphDiff, Snapshot, Value, amend, diff, merge, merge_at, merge_bases,
    rebase, revert,
};
use common::Rng;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

const IDS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

fn random_edit(g: &mut Graph, rng: &mut Rng) {
    let (u, v) = (*rng.pick(&IDS), *rng.pick(&IDS));
    let _ = match rng.below(7) {
        0 | 1 => g.add_node(u),
        2 => g.remove_node(u),
        3 | 4 => g.add_edge(u, v, 1 + rng.below(5)),
        5 => g.set_weight(u, v, rng.below(9)),
        _ => g.set_node_attr(u, "k", rng.below(4) as i64),
    };
}

/// A linear history of `n` commits with random edits and increasing timestamps on some.
fn history(seed: u64, n: usize) -> Vec<Snapshot> {
    let mut rng = Rng::new(seed);
    let mut g = Graph::new(seed.is_multiple_of(2));
    let mut out = Vec::new();
    let mut clock = 0;
    for i in 0..n {
        for _ in 0..1 + rng.below(4) {
            random_edit(&mut g, &mut rng);
        }
        let message = format!("c{i}");
        out.push(if rng.below(2) == 0 {
            clock += rng.below(3) as i64;
            g.commit_at(&message, clock).unwrap()
        } else {
            g.commit(&message)
        });
    }
    out
}

fn correction() -> GraphDiff {
    GraphDiff {
        added_nodes: vec!["fresh".into()],
        node_attr_changes: vec![(
            "fresh".into(),
            "note".into(),
            None,
            Some(Value::from("fixed")),
        )],
        ..GraphDiff::default()
    }
}

#[test]
fn amend_reaches_every_later_version_and_keeps_the_original() {
    for seed in 0..8 {
        let versions = history(seed, 30);
        let tip = versions.last().unwrap();
        let before = tip.to_bytes();
        let k = (seed as usize * 7) % versions.len();
        let fixed = amend(tip, versions[k].version_id(), &correction(), "correction").unwrap();
        assert_eq!(tip.to_bytes(), before, "the original tip is untouched");
        let timeline = fixed.timeline();
        let original = tip.timeline();
        assert_eq!(timeline.len(), original.len() + 1);
        assert_eq!(timeline[..=k], original[..=k], "seed {seed}");
        assert_eq!((timeline[k + 1].1, timeline[k + 1].2), (None, "correction"));
        for (new, old) in timeline[k + 2..].iter().zip(&original[k + 1..]) {
            assert_eq!((new.1, new.2), (old.1, old.2), "message and timestamp kept");
            assert_ne!(new.0, old.0, "replayed commits are new versions");
            let corrected = fixed.ancestor(new.0).unwrap();
            let uncorrected = tip.ancestor(old.0).unwrap();
            assert_eq!(
                diff(&uncorrected, &corrected).unwrap(),
                correction(),
                "seed {seed}"
            );
        }
        assert_eq!(
            fixed.node_attr("fresh", "note").unwrap(),
            Some(Value::from("fixed"))
        );
    }
}

#[test]
fn rebase_replays_commits_in_order() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit_at("base", 0).unwrap();
    let mut feature = base.branch();
    feature.add_node("c").unwrap();
    let f1 = feature.commit("add c");
    feature.set_weight("a", "b", 5).unwrap();
    let f2 = feature.commit_at("slower", 20).unwrap();
    feature.add_edge("b", "c", 2).unwrap();
    let f3 = feature.commit("link c");
    let mut main = base.branch();
    main.add_node("d").unwrap();
    let m1 = main.commit_at("add d", 10).unwrap();
    let moved = rebase(&f3, &m1).unwrap();
    let steps: Vec<(Option<i64>, &str)> = moved.timeline().iter().map(|e| (e.1, e.2)).collect();
    assert_eq!(
        steps,
        [
            (Some(0), "base"),
            (Some(10), "add d"),
            (None, "add c"),
            (Some(20), "slower"),
            (None, "link c")
        ]
    );
    assert_eq!(
        moved.content_digest(),
        merge(&m1, &f3, "merge").unwrap().content_digest()
    );
    // Nothing to replay: onto descends from the snapshot.
    assert!(rebase(&base, &m1).unwrap().same_version(&m1));
    // Rebasing onto an ancestor replays the same changes as new versions.
    let again = rebase(&f3, &f1).unwrap();
    assert!(diff(&again, &f3).unwrap().is_empty());
    assert_ne!(again.version_id(), f3.version_id());
    // A conflicting commit is named.
    let mut other = base.branch();
    other.set_weight("a", "b", 3).unwrap();
    let o1 = other.commit_at("faster", 15).unwrap();
    match rebase(&f3, &o1) {
        Err(Error::ReplayConflict { version, conflicts }) => {
            assert_eq!(version, f2.version_id().to_string());
            assert_eq!(
                conflicts,
                vec![Conflict::Edge {
                    u: "a".into(),
                    v: "b".into(),
                    base: Some(1),
                    ours: Some(3),
                    theirs: Some(5)
                }]
            );
        }
        other => panic!("expected a replay conflict, got {other:?}"),
    }
    // Timestamps cannot go back in time on the new base.
    let mut late = base.branch();
    late.add_node("z").unwrap();
    let late = late.commit_at("late", 100).unwrap();
    match rebase(&f3, &late) {
        Err(Error::TimeOrder {
            version,
            timestamp,
            parent,
        }) => {
            let early = f3.timeline().into_iter().find(|e| e.1 == Some(timestamp));
            assert_eq!(version, early.map(|e| e.0.to_string()));
            assert!(timestamp < 100 && parent == 100);
        }
        other => panic!("expected an error about times, got {other:?}"),
    }
    let unrelated = Graph::undirected().commit("x");
    assert_eq!(
        rebase(&f3, &unrelated).unwrap_err(),
        Error::UnrelatedLineage
    );
}

/// `on` with the value `k` of one of the nodes a, b, c and d.
fn set(on: &Snapshot, node: &str, value: i64) -> Snapshot {
    let mut w = on.branch();
    w.set_node_attr(node, "k", value).unwrap();
    w.commit(&format!("{node} = {value}"))
}

fn values(s: &Snapshot) -> [Option<i64>; 4] {
    ["a", "b", "c", "d"].map(|node| match s.node_attr(node, "k").unwrap() {
        Some(Value::Int(value)) => Some(value),
        None => None,
        other => panic!("{other:?}"),
    })
}

fn messages(s: &Snapshot) -> Vec<String> {
    s.timeline().iter().map(|e| e.2.to_string()).collect()
}

#[test]
fn rebase_leaves_out_what_the_new_base_has_merged() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    let root = g.commit("root");
    let first = set(&root, "a", 1);
    let second = set(&first, "b", 1);
    let main = merge(&set(&root, "c", 1), &first, "merge the first part").unwrap();
    let undone = revert(&main, first.version_id(), "not this").unwrap();
    // The first part has been undone since, and stays so.
    let moved = rebase(&second, &undone).unwrap();
    assert_eq!(moved.parent_id(), Some(undone.version_id()));
    assert_eq!(moved.message(), "b = 1");
    assert_eq!(values(&moved), [None, Some(1), Some(1), None]);
    // Nothing is left if all of it has been merged.
    let all = merge(&main, &second, "merge the rest").unwrap();
    assert!(rebase(&second, &all).unwrap().same_version(&all));
}

#[test]
fn rebase_and_amend_make_merges_again() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    let root = g.commit("root");
    let old = set(&root, "c", 1);
    let new = set(&old, "c", 2);
    let merged = merge(&set(&root, "a", 1), &old, "merge the old base").unwrap();
    let feature = set(&merged, "b", 1);
    // The new base has the change of the merge already, and a later one of the same value.
    let moved = rebase(&feature, &new).unwrap();
    let expected = [
        "root",
        "c = 1",
        "c = 2",
        "a = 1",
        "merge the old base",
        "b = 1",
    ];
    assert_eq!(messages(&moved), expected);
    assert_eq!(values(&moved), [Some(1), Some(1), Some(2), None]);
    // On a base without it, the merge brings what it brought, and what it merged stays known.
    let moved = rebase(&feature, &set(&root, "d", 1)).unwrap();
    assert_eq!(values(&moved), [Some(1), Some(1), Some(1), Some(1)]);
    assert_eq!(merge_bases(&moved, &new), Ok(vec![old.version_id()]));

    // The branch that is replayed has been merged itself before: its first commit is known to the
    // merged version, although the new base has only a copy of it.
    let first = set(&root, "a", 1);
    let main = merge(&old, &first, "merge the first part").unwrap();
    let feature = merge(&set(&first, "a", 2), &main, "merge main").unwrap();
    let moved = rebase(&feature, &set(&root, "d", 1)).unwrap();
    assert_eq!(values(&moved), [Some(2), None, Some(1), Some(1)]);

    // A correction of what both sides of a merge began with.
    let start = set(&root, "a", 1);
    let side = set(&start, "b", 1);
    let merged = merge(&set(&start, "c", 1), &side, "merge the side").unwrap();
    let wrong = (
        "a".into(),
        "k".into(),
        Some(Value::Int(1)),
        Some(Value::Int(5)),
    );
    let correction = GraphDiff {
        node_attr_changes: vec![wrong],
        ..GraphDiff::default()
    };
    let fixed = amend(
        &set(&merged, "d", 1),
        start.version_id(),
        &correction,
        "fix",
    )
    .unwrap();
    let expected = ["root", "a = 1", "fix", "c = 1", "merge the side", "d = 1"];
    assert_eq!(messages(&fixed), expected);
    assert_eq!(values(&fixed), [Some(5), Some(1), Some(1), Some(1)]);
    let later = merge(&fixed, &set(&side, "b", 2), "merge the side again").unwrap();
    assert_eq!(values(&later), [Some(5), Some(2), Some(1), Some(1)]);
}

#[test]
fn revert_undoes_one_commit_with_the_three_way_rule() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let root = g.commit("root");
    g.add_node("c").unwrap();
    let v1 = g.commit("add c");
    g.add_edge("a", "b", 2).unwrap();
    let v2 = g.commit("link");
    g.set_node_attr("c", "k", 1).unwrap();
    let v3 = g.commit("tag c");
    let undone = revert(&v3, v2.version_id(), "revert link").unwrap();
    assert_eq!(undone.parent_id(), Some(v3.version_id()));
    let d = diff(&v3, &undone).unwrap();
    assert_eq!(d.removed_edges, vec![("a".into(), "b".into(), 2)]);
    assert_eq!(d.len(), 1);
    // Reverting "add c" now conflicts: c carries an attribute set later.
    assert!(matches!(
        revert(&v3, v1.version_id(), "revert c"),
        Err(Error::MergeConflict(_))
    ));
    g.set_weight("a", "b", 7).unwrap();
    let v4 = g.commit("reweigh");
    assert!(matches!(
        revert(&v4, v2.version_id(), "revert link"),
        Err(Error::MergeConflict(_))
    ));
    assert!(matches!(
        revert(&v4, root.version_id(), "x"),
        Err(Error::InvalidArgument(_))
    ));
    let mut side = root.branch();
    side.add_node("s").unwrap();
    let side = side.commit("side");
    match revert(&v4, side.version_id(), "x") {
        Err(e @ Error::NotInHistory { .. }) => assert_eq!(
            e.to_string(),
            format!(
                "version {} is neither an ancestor of version {} nor merged into its history",
                side.version_id(),
                v4.version_id()
            )
        ),
        other => panic!("a sibling that was never merged is refused, got {other:?}"),
    }
    assert_eq!(
        revert(&v4, Graph::directed().commit("x").version_id(), "x").unwrap_err(),
        Error::UnrelatedLineage
    );
    // Amending the root appends a correction to it.
    let fixed = amend(&v4, root.version_id(), &correction(), "fix root").unwrap();
    assert_eq!(fixed.depth(), v4.depth() + 1);
    assert!(fixed.has_node("fresh") && fixed.has_edge("a", "b"));
}

/// The reproduction of issue #268 and its variations: a commit that reached a branch through a
/// three-way merge is reverted like an ancestor, with the inverse of its own changes, however
/// many merges it went through.
#[test]
fn revert_undoes_commits_merged_into_the_history() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let base = g.commit("base");
    let mut x = base.branch();
    x.add_edge("a", "b", 1).unwrap();
    let ours = x.commit("ours");
    let mut y = base.branch();
    y.add_edge("b", "c", 1).unwrap();
    let theirs = y.commit("theirs");
    let merged = merge(&ours, &theirs, "merge").unwrap();
    let edge = |u: &str, v: &str, w: u64| -> (Arc<str>, Arc<str>, u64) { (u.into(), v.into(), w) };
    let reverted = revert(&merged, ours.version_id(), "r").unwrap();
    assert_eq!(reverted.edges(), vec![edge("b", "c", 1)]);
    let undone = revert(&merged, theirs.version_id(), "undo theirs").unwrap();
    assert_eq!(undone.edges(), vec![edge("a", "b", 1)]);
    assert_eq!(undone.parent_id(), Some(merged.version_id()));
    assert_eq!(undone.message(), "undo theirs");
    // Merges with a timestamp record the merged version too.
    let timed = merge_at(&ours, &theirs, "timed", 5).unwrap();
    assert_eq!(
        revert(&timed, theirs.version_id(), "r").unwrap().edges(),
        vec![edge("a", "b", 1)]
    );

    // A commit that came in through a merge of a merge.
    let mut z = theirs.branch();
    z.add_node("d").unwrap();
    let z1 = z.commit("z1");
    let mut w = base.branch();
    w.add_node("e").unwrap();
    let carrier = merge(&w.commit("w"), &z1, "carry z1").unwrap();
    let mut m = merged.branch();
    m.add_node("f").unwrap();
    let main = merge(&m.commit("f"), &carrier, "merge the carrier").unwrap();
    let without_d = revert(&main, z1.version_id(), "r").unwrap();
    assert!(!without_d.has_node("d") && without_d.has_node("e") && without_d.has_node("f"));
    let without_bc = revert(&main, theirs.version_id(), "r").unwrap();
    assert_eq!(without_bc.edges(), vec![edge("a", "b", 1)]);

    // Later changes to a merged element are conflicts, exactly as `apply_diff` reports them.
    let mut later = merged.branch();
    later.set_weight("b", "c", 7).unwrap();
    let later = later.commit("reweigh");
    let mut manual = later.branch();
    let conflict = manual
        .apply_diff(&diff(&theirs, &base).unwrap())
        .unwrap_err();
    assert!(matches!(conflict, Error::MergeConflict(_)));
    assert_eq!(
        revert(&later, theirs.version_id(), "r").unwrap_err(),
        conflict
    );

    // A version merged only into a descendant, or a newer one, is not contained.
    for (snapshot, version) in [(&ours, &theirs), (&theirs, &merged), (&carrier, &ours)] {
        assert_eq!(
            revert(snapshot, version.version_id(), "r").unwrap_err(),
            Error::NotInHistory {
                version: version.version_id().to_string(),
                snapshot: snapshot.version_id().to_string(),
            }
        );
    }

    // Corrections replay merge commits with their records: after amending the base, the merged
    // commits can still be reverted on the corrected tip.
    let fixed = amend(&main, base.version_id(), &correction(), "fix").unwrap();
    assert_ne!(fixed.version_id(), main.version_id());
    let undone = revert(&fixed, z1.version_id(), "r").unwrap();
    assert!(!undone.has_node("d") && undone.has_node("fresh"));
}

// ---------------------------------------------------------------------------------------------
// Property: on random histories with merges, `revert` of any commit that the snapshot contains
// equals applying `diff(commit, parent)` to the snapshot, and fails exactly when that fails; a
// commit the snapshot does not contain, by the test's own records of parents and merges, is
// refused with `NotInHistory`.

const NODES: u8 = 4;

#[derive(Clone, Debug)]
enum Edit {
    AddNode(u8),
    RemoveNode(u8),
    AddEdge(u8, u8, u64),
    SetWeight(u8, u8, u64),
    RemoveEdge(u8, u8),
    SetNodeAttr(u8, i64),
    RemoveNodeAttr(u8),
    SetEdgeAttr(u8, u8, i64),
}

#[derive(Clone, Debug)]
enum Step {
    /// Commits the edits that apply on a branch of a version, counted back from the newest one
    /// (modulo the versions so far).
    Commit(usize, Vec<Edit>),
    /// Merges the second version into the first (both counted back from the newest one).
    Merge(usize, usize),
}

fn node_id(i: u8) -> String {
    format!("n{i}")
}

fn edit() -> impl Strategy<Value = Edit> {
    let n = || 0..NODES;
    prop_oneof![
        2 => n().prop_map(Edit::AddNode),
        1 => n().prop_map(Edit::RemoveNode),
        4 => (n(), n(), 1u64..4).prop_map(|(u, v, w)| Edit::AddEdge(u, v, w)),
        2 => (n(), n(), 1u64..4).prop_map(|(u, v, w)| Edit::SetWeight(u, v, w)),
        1 => (n(), n()).prop_map(|(u, v)| Edit::RemoveEdge(u, v)),
        2 => (n(), 0i64..3).prop_map(|(u, k)| Edit::SetNodeAttr(u, k)),
        1 => n().prop_map(Edit::RemoveNodeAttr),
        1 => (n(), n(), 0i64..3).prop_map(|(u, v, k)| Edit::SetEdgeAttr(u, v, k)),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let edits = || prop::collection::vec(edit(), 1..5);
    prop_oneof![
        2 => (any::<usize>(), edits()).prop_map(|(back, edits)| Step::Commit(back, edits)),
        // Commits on the newest version make the changes that conflict with a revert.
        2 => edits().prop_map(|edits| Step::Commit(0, edits)),
        2 => (any::<usize>(), any::<usize>()).prop_map(|(ours, theirs)| Step::Merge(ours, theirs)),
    ]
}

fn apply_edit(g: &mut Graph, e: &Edit) -> chronograph_core::Result<()> {
    match *e {
        Edit::AddNode(u) => g.add_node(&node_id(u)),
        Edit::RemoveNode(u) => g.remove_node(&node_id(u)),
        Edit::AddEdge(u, v, w) => g.add_edge(&node_id(u), &node_id(v), w),
        Edit::SetWeight(u, v, w) => g.set_weight(&node_id(u), &node_id(v), w),
        Edit::RemoveEdge(u, v) => g.remove_edge(&node_id(u), &node_id(v)),
        Edit::SetNodeAttr(u, k) => g.set_node_attr(&node_id(u), "k", k),
        Edit::RemoveNodeAttr(u) => g.remove_node_attr(&node_id(u), "k"),
        Edit::SetEdgeAttr(u, v, k) => g.set_edge_attr(&node_id(u), &node_id(v), "k", k),
    }
}

/// A version of a generated history with its parent and, for a merge, the version it merged, as
/// recorded by the test (not read from the library).
struct Recorded {
    snap: Snapshot,
    parent: Option<usize>,
    merged: Option<usize>,
}

/// What the campaign exercised, so that coverage is observed rather than assumed.
#[derive(Default)]
struct Tally {
    histories: u64,
    merges: u64,
    merge_conflicts: u64,
    ancestors_reverted: u64,
    ancestors_conflicting: u64,
    merged_reverted: u64,
    /// Merged-in commits reverted whose parent is not in the snapshot's ancestry either, so
    /// that the merge base and the commit's parent differ.
    merged_past_their_fork: u64,
    merged_conflicting: u64,
    refused: u64,
    roots: u64,
}

/// The versions that version `s` contains by the test's records: itself, its ancestors and,
/// recursively, the versions merged into them.
fn contains(versions: &[Recorded], s: usize) -> BTreeSet<usize> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![s];
    while let Some(v) = stack.pop() {
        if seen.insert(v) {
            stack.extend(versions[v].parent);
            stack.extend(versions[v].merged);
        }
    }
    seen
}

/// Whether version `a` is version `b` or one of its ancestors, by the test's records.
fn is_ancestor(versions: &[Recorded], a: usize, b: usize) -> bool {
    let mut at = Some(b);
    while let Some(i) = at {
        if i == a {
            return true;
        }
        at = versions[i].parent;
    }
    false
}

fn check_revert(
    versions: &[Recorded],
    s: usize,
    c: usize,
    contained: bool,
    tally: &mut Tally,
) -> Result<(), String> {
    let (snap, commit) = (&versions[s].snap, &versions[c].snap);
    let what = format!("revert of version {c} on version {s}");
    let got = revert(snap, commit.version_id(), "revert");
    if !contained {
        let refused = Error::NotInHistory {
            version: commit.version_id().to_string(),
            snapshot: snap.version_id().to_string(),
        };
        if got.as_ref().err() != Some(&refused) {
            return Err(format!("{what}: not contained, got {got:?}"));
        }
        tally.refused += 1;
        return Ok(());
    }
    let Some(p) = versions[c].parent else {
        return match got {
            Err(Error::InvalidArgument(_)) => {
                tally.roots += 1;
                Ok(())
            }
            other => Err(format!("{what}: the root, got {other:?}")),
        };
    };
    // The oracle: the commit's own change set, computed by `diff` from the recorded parent,
    // applied with the three-way rule.
    let mut w = snap.branch();
    let expected = diff(commit, &versions[p].snap)
        .and_then(|d| w.apply_diff(&d))
        .map(|()| w.commit("revert"));
    let merged_in = !is_ancestor(versions, c, s);
    match (got, expected) {
        (Ok(r), Ok(e)) => {
            if r.parent_id() != Some(snap.version_id()) || r.message() != "revert" {
                return Err(format!(
                    "{what}: not a child of the snapshot with the message"
                ));
            }
            let apart = diff(&e, &r).map_err(|e| e.to_string())?;
            if !apart.is_empty() || r.content_digest() != e.content_digest() {
                return Err(format!(
                    "{what}: differs from apply_diff(diff(commit, parent)) by {apart:?}"
                ));
            }
            if merged_in {
                tally.merged_reverted += 1;
                if !is_ancestor(versions, p, s) {
                    tally.merged_past_their_fork += 1;
                }
            } else {
                tally.ancestors_reverted += 1;
            }
        }
        (Err(a), Err(b)) if a == b => {
            if merged_in {
                tally.merged_conflicting += 1;
            } else {
                tally.ancestors_conflicting += 1;
            }
        }
        (got, want) => {
            return Err(format!(
                "{what}: revert gives {:?}, apply_diff(diff(commit, parent)) gives {:?}",
                got.map(|r| r.edges()),
                want.map(|e| e.edges())
            ));
        }
    }
    Ok(())
}

fn run_merged_history(directed: bool, steps: &[Step], tally: &mut Tally) -> Result<(), String> {
    let mut g = Graph::new(directed);
    g.add_nodes((0..NODES).map(node_id))
        .map_err(|e| e.to_string())?;
    let root = g.commit("root");
    let mut versions = vec![Recorded {
        snap: root,
        parent: None,
        merged: None,
    }];
    for (i, step) in steps.iter().enumerate() {
        let back = |k: usize| versions.len() - 1 - k % versions.len();
        match step {
            Step::Commit(from, edits) => {
                let from = back(*from);
                let mut w = versions[from].snap.branch();
                for e in edits {
                    let _ = apply_edit(&mut w, e);
                }
                versions.push(Recorded {
                    snap: w.commit(&format!("commit {i}")),
                    parent: Some(from),
                    merged: None,
                });
            }
            Step::Merge(ours, theirs) => {
                let (o, t) = (back(*ours), back(*theirs));
                match merge(&versions[o].snap, &versions[t].snap, &format!("merge {i}")) {
                    Ok(snap) => {
                        tally.merges += 1;
                        versions.push(Recorded {
                            snap,
                            parent: Some(o),
                            merged: Some(t),
                        });
                    }
                    Err(Error::MergeConflict(_)) => tally.merge_conflicts += 1,
                    Err(e) => return Err(format!("step {i}: merging {t} into {o} failed: {e}")),
                }
            }
        }
    }
    for s in 0..versions.len() {
        let contained = contains(&versions, s);
        for c in 0..versions.len() {
            check_revert(&versions, s, c, contained.contains(&c), tally)?;
        }
    }
    let tip = &versions[versions.len() - 1].snap;
    let other = Graph::new(directed).commit("another lineage");
    match revert(tip, other.version_id(), "r") {
        Err(Error::UnrelatedLineage) => {}
        got => return Err(format!("a version of another lineage: {got:?}")),
    }
    tally.histories += 1;
    Ok(())
}

fn merged_revert_campaign(name: &str, directed: bool, default_seed: u64) {
    let cases = std::env::var("CHRONOGRAPH_PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(128);
    let seed = std::env::var("CHRONOGRAPH_PROPTEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_seed);
    let mut runner = TestRunner::new(Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        ..Config::default()
    });
    let tally = RefCell::new(Tally::default());
    let result = runner.run(&prop::collection::vec(step(), 6..26), |steps| {
        run_merged_history(directed, &steps, &mut tally.borrow_mut()).map_err(TestCaseError::fail)
    });
    let t = tally.borrow();
    eprintln!(
        "[revert campaign] {name}: seed={seed} histories={} merges={} merge_conflicts={} \
         ancestors_reverted={} ancestors_conflicting={} merged_reverted={} \
         merged_past_their_fork={} merged_conflicting={} refused={} roots={}",
        t.histories,
        t.merges,
        t.merge_conflicts,
        t.ancestors_reverted,
        t.ancestors_conflicting,
        t.merged_reverted,
        t.merged_past_their_fork,
        t.merged_conflicting,
        t.refused,
        t.roots
    );
    if let Err(e) = result {
        panic!("{name} failed (seed {seed}): {e}");
    }
    assert!(
        t.merged_reverted > 0
            && t.merged_past_their_fork > 0
            && t.merged_conflicting > 0
            && t.refused > 0,
        "{name}: the histories did not exercise every case"
    );
}

#[test]
fn revert_of_merged_commits_on_random_directed_histories() {
    merged_revert_campaign(
        "revert_of_merged_commits_on_random_directed_histories",
        true,
        0x0002_68D1,
    );
}

#[test]
fn revert_of_merged_commits_on_random_undirected_histories() {
    merged_revert_campaign(
        "revert_of_merged_commits_on_random_undirected_histories",
        false,
        0x0002_680D,
    );
}

/// Two branches change the same, and one of them takes it back and knows what the other one has done. A rebase makes
/// copies of the commits of the other one. That is nothing new for a merge of the two, which brings back what was taken
/// back.
#[test]
fn copies_of_commits_that_the_other_side_knows_are_no_news() {
    type Edit = fn(&mut Graph) -> chronograph_core::Result<()>;
    let edits: [[Edit; 2]; 3] = [
        [
            |g| g.set_node_attr("a", "x", 2),
            |g| g.set_node_attr("a", "x", 1),
        ],
        [|g| g.set_weight("a", "b", 2), |g| g.set_weight("a", "b", 1)],
        [|g| g.remove_edge("a", "b"), |g| g.add_edge("a", "b", 1)],
    ];
    for [change, undo] in edits {
        for before in 0..3 {
            let mut g = Graph::undirected();
            g.add_nodes(["a", "b"]).unwrap();
            g.set_node_attr("a", "x", 1).unwrap();
            g.add_edge("a", "b", 1).unwrap();
            let root = g.commit("root");
            let commit = |on: &Snapshot, edit: &dyn Fn(&mut Graph)| {
                let mut w = on.branch();
                edit(&mut w);
                w.commit("commit")
            };
            let change = |on: &Snapshot| commit(on, &|g| change(g).unwrap());
            // Other commits of the first branch come before.
            let start = (0..before).fold(root.clone(), |on, i| {
                commit(&on, &|g| g.set_node_attr("b", "i", i).unwrap())
            });
            let (mine, theirs) = (change(&start), change(&root));
            let both = merge(&theirs, &mine, "both").unwrap();
            let undone = commit(&theirs, &|g| undo(g).unwrap());
            let mine = merge(&mine, &undone, "changed here, and not there in the end").unwrap();
            let theirs = merge(&undone, &both, "taken back after both").unwrap();
            let end = merge(&mine, &theirs, "taken back").unwrap();
            assert_eq!(end.node_attrs("a"), root.node_attrs("a"));
            assert_eq!(end.edges(), root.edges());
            let news = commit(&root, &|g| g.add_node("news").unwrap());
            let moved = rebase(&end, &news).unwrap();
            assert_eq!(moved.node_attrs("a"), root.node_attrs("a"));
            assert_eq!(moved.edges(), root.edges());
        }
    }
}
