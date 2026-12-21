//! Rebase, amend and revert: replayed histories keep messages and timestamps, corrections reach
//! every later version, the original history stays intact, and conflicts name the commit that
//! does not apply.

mod common;

use chronograph_core::{
    Conflict, Error, Graph, GraphDiff, Snapshot, Value, amend, diff, merge, rebase, revert,
};
use common::Rng;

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
    assert!(matches!(rebase(&f3, &late), Err(Error::InvalidArgument(_))));
    let unrelated = Graph::undirected().commit("x");
    assert_eq!(
        rebase(&f3, &unrelated).unwrap_err(),
        Error::UnrelatedLineage
    );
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
    assert!(matches!(
        revert(&v4, side.version_id(), "x"),
        Err(Error::NotDescendant { .. })
    ));
    // Amending the root appends a correction to it.
    let fixed = amend(&v4, root.version_id(), &correction(), "fix root").unwrap();
    assert_eq!(fixed.depth(), v4.depth() + 1);
    assert!(fixed.has_node("fresh") && fixed.has_edge("a", "b"));
}
