//! Change-set application and three-way merges, checked against an independent model: per
//! node and edge the standard three-way rule, then "every edge has both endpoints".

mod common;

use chronograph_core::{
    Conflict, Error, Graph, GraphDiff, Snapshot, common_ancestor, diff, diff_since_common_ancestor,
    merge, merge_bases, merge_changes, revert,
};
use common::{Model, Rng, content, model_content, three_way};

fn conflicts(e: Error) -> Vec<Conflict> {
    match e {
        Error::MergeConflict(c) => c,
        other => panic!("expected a merge conflict, got {other:?}"),
    }
}

fn base() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "d", 3)])
        .unwrap();
    g.commit("base")
}

#[test]
fn disjoint_changes_merge_in_both_directions() {
    let base = base();
    let mut left = base.branch();
    left.add_node("e").unwrap();
    left.add_edge("d", "e", 4).unwrap();
    left.set_weight("a", "b", 10).unwrap();
    let left = left.commit("left");
    let mut right = base.branch();
    right.remove_edge("b", "c").unwrap();
    right.add_edge("a", "c", 7).unwrap();
    let right = right.commit("right");

    let lr = merge(&left, &right, "right into left").unwrap();
    let rl = merge(&right, &left, "left into right").unwrap();
    assert_eq!(content(&lr), content(&rl));
    assert_eq!(lr.parent_id(), Some(left.version_id()));
    assert_eq!(lr.message(), "right into left");
    assert_eq!(
        content(&lr).1,
        vec![
            ("a".into(), "b".into(), 10),
            ("a".into(), "c".into(), 7),
            ("c".into(), "d".into(), 3),
            ("d".into(), "e".into(), 4),
        ]
    );
    // The merge commit is an ordinary descendant of `ours`: indexes move to it.
    let d = diff(&left, &lr).unwrap();
    assert_eq!(d.added_edges, vec![("a".into(), "c".into(), 7)]);
    assert_eq!(d.removed_edges, vec![("b".into(), "c".into(), 2)]);
    assert_eq!(common_ancestor(&lr, &right).unwrap(), base.version_id());
}

#[test]
fn identical_changes_on_both_sides_are_not_conflicts() {
    let base = base();
    let edit = |g: &mut Graph| {
        g.set_weight("a", "b", 5).unwrap();
        g.remove_node("d").unwrap();
        g.add_node("x").unwrap();
    };
    let (mut l, mut r) = (base.branch(), base.branch());
    edit(&mut l);
    edit(&mut r);
    let (l, r) = (l.commit("l"), r.commit("r"));
    let m = merge(&l, &r, "").unwrap();
    assert!(diff(&l, &m).unwrap().is_empty());
}

#[test]
fn every_conflict_is_reported_and_nothing_changes() {
    let base = base();
    let mut ours = base.branch();
    ours.set_weight("a", "b", 2).unwrap(); // theirs sets 3
    ours.remove_edge("b", "c").unwrap(); // theirs reweights it
    ours.add_edge("d", "a", 1).unwrap(); // keeps d in use; theirs removes d
    ours.add_node("solo").unwrap();
    let ours = ours.commit("ours");
    let mut theirs = base.branch();
    theirs.set_weight("a", "b", 3).unwrap();
    theirs.set_weight("b", "c", 9).unwrap();
    theirs.remove_node("d").unwrap();
    theirs.add_edge("c", "a", 4).unwrap();
    let theirs = theirs.commit("theirs");

    let mut g = ours.branch();
    g.add_edge("solo", "a", 1).unwrap();
    let err = g
        .apply_diff(&diff_since_common_ancestor(&ours, &theirs).unwrap())
        .unwrap_err();
    let found = conflicts(err.clone());
    assert_eq!(
        found,
        vec![
            Conflict::Edge {
                u: "a".into(),
                v: "b".into(),
                base: Some(1),
                ours: Some(2),
                theirs: Some(3)
            },
            Conflict::Edge {
                u: "b".into(),
                v: "c".into(),
                base: Some(2),
                ours: None,
                theirs: Some(9)
            },
            Conflict::NodeInUse {
                node: "d".into(),
                edges: vec![("d".into(), "a".into())]
            },
        ]
    );
    assert!(err.to_string().starts_with("3 merge conflict(s): edge"));
    // Atomic: the workspace and its pending change set are untouched.
    assert!(g.has_edge("solo", "a") && !g.has_edge("c", "a"));
    let after = g.commit("after failed apply");
    let d = diff(&ours, &after).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d.added_edges, vec![("solo".into(), "a".into(), 1)]);
    assert_eq!(
        merge(&ours, &theirs, "").unwrap_err(),
        Error::MergeConflict(found)
    );
}

#[test]
fn missing_endpoints_are_conflicts() {
    let base = base();
    let mut ours = base.branch();
    ours.remove_node("a").unwrap();
    let ours = ours.commit("ours");
    let mut theirs = base.branch();
    theirs.add_edge("d", "a", 5).unwrap();
    let theirs = theirs.commit("theirs");
    let found = conflicts(merge(&ours, &theirs, "").unwrap_err());
    assert_eq!(
        found,
        vec![Conflict::MissingEndpoint {
            u: "d".into(),
            v: "a".into(),
            node: "a".into()
        }]
    );
    // The other direction: theirs removed `a`, which ours still uses for the new edge.
    let found = conflicts(merge(&theirs, &ours, "").unwrap_err());
    assert_eq!(
        found,
        vec![Conflict::NodeInUse {
            node: "a".into(),
            edges: vec![("d".into(), "a".into())]
        }]
    );
}

#[test]
fn independent_conflicts_of_one_element_are_all_reported() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let mut x = base.branch();
    x.set_node_attr("a", "x", 1).unwrap();
    x.add_edge("a", "b", 1).unwrap();
    let x = x.commit("x");
    let mut y = base.branch();
    y.remove_node("a").unwrap();
    let y = y.commit("y");
    // Removing `a` would drop a new incident edge and a new attribute: two conflicts.
    let mut w = x.branch();
    w.add_node("pending").unwrap();
    let change = diff_since_common_ancestor(&x, &y).unwrap();
    let found = conflicts(w.apply_diff(&change).unwrap_err());
    assert_eq!(
        found,
        vec![
            Conflict::NodeInUse {
                node: "a".into(),
                edges: vec![("a".into(), "b".into())]
            },
            Conflict::AttributesInUse {
                u: "a".into(),
                v: None,
                keys: vec!["x".into()]
            },
        ]
    );
    let after = diff(&x, &w.commit("after")).unwrap();
    assert_eq!(
        (after.len(), after.added_nodes),
        (1, vec!["pending".into()])
    );
    assert_eq!(merge(&x, &y, "").unwrap_err(), Error::MergeConflict(found));
    assert_eq!(
        conflicts(merge(&y, &x, "").unwrap_err()),
        vec![
            Conflict::MissingEndpoint {
                u: "a".into(),
                v: "b".into(),
                node: "a".into()
            },
            Conflict::MissingAttributeTarget {
                u: "a".into(),
                v: None,
                key: "x".into()
            },
        ]
    );
    // Every missing endpoint of an edge is a conflict; a self-loop's endpoint counts once.
    for directed in [true, false] {
        let mut empty = Graph::new(directed);
        let change = GraphDiff {
            added_edges: vec![("p".into(), "q".into(), 1), ("s".into(), "s".into(), 2)],
            ..GraphDiff::default()
        };
        let missing = |u: &str, v: &str, node: &str| Conflict::MissingEndpoint {
            u: u.into(),
            v: v.into(),
            node: node.into(),
        };
        assert_eq!(
            conflicts(empty.apply_diff(&change).unwrap_err()),
            vec![
                missing("p", "q", "p"),
                missing("p", "q", "q"),
                missing("s", "s", "s")
            ]
        );
        assert!(!empty.has_uncommitted_edits() && empty.node_count() == 0);
    }
}

#[test]
fn ancestors_descendants_and_repeated_application() {
    let base = base();
    let mut g = base.branch();
    g.add_node("x").unwrap();
    let child = g.commit("child");
    g.remove_edge("a", "b").unwrap();
    let grandchild = g.commit("grandchild");
    // Merging an ancestor changes nothing; merging a descendant yields its content.
    assert!(
        diff(&grandchild, &merge(&grandchild, &base, "").unwrap())
            .unwrap()
            .is_empty()
    );
    let forward = merge(&child, &grandchild, "ff").unwrap();
    assert_eq!(content(&forward), content(&grandchild));
    assert_eq!(forward.parent_id(), Some(child.version_id()));
    // Applying a change set twice: the second application is a no-op.
    let patch = diff(&base, &grandchild).unwrap();
    let mut w = base.branch();
    w.apply_diff(&patch).unwrap();
    w.apply_diff(&patch).unwrap();
    assert_eq!(content(&w.commit("")), content(&grandchild));
    // Unrelated lineages.
    assert_eq!(
        merge(&base, &Graph::directed().commit(""), "").unwrap_err(),
        Error::UnrelatedLineage
    );
}

fn conflict(base: Option<u64>, ours: Option<u64>, theirs: Option<u64>) -> Vec<Conflict> {
    vec![Conflict::Edge {
        u: "a".into(),
        v: "b".into(),
        base,
        ours,
        theirs,
    }]
}

/// `on` with another weight of the edge from `a` to `b`.
fn weigh(on: &Snapshot, weight: u64) -> Snapshot {
    let mut w = on.branch();
    w.set_weight("a", "b", weight).unwrap();
    w.commit(&format!("weight {weight}"))
}

#[test]
fn a_branch_merged_again_brings_only_what_is_new() {
    let root = base(); // the edge from `a` to `b` has the weight 1
    let first = weigh(&root, 2);
    let mut ours = root.branch();
    ours.add_node("mine").unwrap();
    let merged = merge(&ours.commit("ours"), &first, "merge the first part").unwrap();
    assert_eq!(merge_bases(&merged, &first), Ok(vec![first.version_id()]));

    // Undone since: that stays, and the rest comes.
    let undone = revert(&merged, first.version_id(), "not this").unwrap();
    let mut theirs = first.branch();
    theirs.add_node("later").unwrap();
    let second = theirs.commit("second part");
    let changes = merge_changes(&undone, &second).unwrap();
    assert_eq!(
        (&changes.added_nodes[..], changes.len()),
        (&["later".into()][..], 1)
    );
    let again = merge(&undone, &second, "merge the second part").unwrap();
    assert_eq!(again.weight("a", "b"), Ok(1));
    assert!(again.has_node("later"));
    assert_eq!(diff(&undone, &again), Ok(changes));
    // To have it after all, the undoing is undone.
    let after_all = revert(&again, undone.version_id(), "this after all").unwrap();
    assert_eq!(after_all.weight("a", "b"), Ok(2));

    // Changed by the branch alone since: that is no conflict. It is one if `ours` has undone it.
    let third = weigh(&second, 3);
    let latest = merge(&merged, &third, "merge the third part").unwrap();
    assert_eq!(latest.weight("a", "b"), Ok(3));
    let error = merge(&undone, &third, "").unwrap_err();
    assert_eq!(conflicts(error), conflict(Some(2), Some(1), Some(3)));

    // The functions that follow the parents are what they were.
    assert_eq!(common_ancestor(&merged, &third), Ok(root.version_id()));
    let since = diff_since_common_ancestor(&merged, &third).unwrap();
    assert_eq!(since.weight_changes, [("a".into(), "b".into(), 1, 3)]);
}

#[test]
fn branches_that_merged_each_other_start_from_the_latest_change() {
    let root = base();
    let mut other = root.branch();
    other.add_node("x").unwrap();
    let (left, right) = (weigh(&root, 2), other.commit("another change"));
    // Neither of these contains the other one.
    let ours = merge(&left, &right, "right into left").unwrap();
    let theirs = merge(&right, &left, "left into right").unwrap();
    assert_eq!(content(&ours), content(&theirs));
    let bases = vec![right.version_id(), left.version_id()];
    assert_eq!(merge_bases(&ours, &theirs), Ok(bases));
    assert!(merge_changes(&ours, &theirs).unwrap().is_empty());

    // The weight comes from `left`; `right` has an older one, which does not count.
    let weight = |a: &Snapshot, b: &Snapshot| merge(a, b, "").and_then(|m| m.weight("a", "b"));
    assert_eq!(weight(&weigh(&ours, 3), &theirs), Ok(3));
    assert_eq!(weight(&ours, &weigh(&theirs, 3)), Ok(3));
    // Undoing the change is a change, too, although `right` has this value.
    let undone = revert(&ours, left.version_id(), "").unwrap();
    assert_eq!(weight(&undone, &theirs), Ok(1));
    let error = merge(&undone, &weigh(&theirs, 3), "").unwrap_err();
    assert_eq!(conflicts(error), conflict(Some(2), Some(1), Some(3)));

    // Both have changed it, and each branch takes the weight of the other one: there is none that
    // they started from. The conflict names the last one that they had in common.
    let (left, right) = (weigh(&ours, 5), weigh(&theirs, 7));
    let ours = merge(&weigh(&left, 7), &right, "right into left").unwrap();
    let theirs = merge(&weigh(&right, 5), &left, "left into right").unwrap();
    let error = merge(&ours, &theirs, "").unwrap_err();
    assert_eq!(conflicts(error), conflict(Some(2), Some(7), Some(5)));
    let changes = merge_changes(&ours, &theirs).unwrap();
    assert_eq!(changes.weight_changes, [("a".into(), "b".into(), 2, 5)]);
    let error = ours.branch().apply_diff(&changes).unwrap_err();
    assert_eq!(conflicts(error), conflict(Some(2), Some(7), Some(5)));
    // With the same weight on both sides, they merge again.
    assert_eq!(weight(&weigh(&ours, 5), &theirs), Ok(5));
}

#[test]
fn merge_bases_of_versions_that_are_one_line_or_unrelated() {
    let root = base();
    let child = weigh(&root, 2);
    for (a, b) in [(&root, &child), (&child, &root), (&root, &root)] {
        assert_eq!(merge_bases(a, b), Ok(vec![root.version_id()]));
    }
    assert_eq!(merge_changes(&root, &child), diff(&root, &child));
    assert_eq!(merge_changes(&child, &root), Ok(GraphDiff::default()));
    let strangers = [Graph::directed().commit(""), root.without_history()];
    for stranger in &strangers {
        assert_eq!(merge_bases(&child, stranger), Err(Error::UnrelatedLineage));
        assert_eq!(
            merge_changes(&child, stranger),
            Err(Error::UnrelatedLineage)
        );
    }
}

#[test]
fn cherry_picking_and_reverting_with_change_sets() {
    let base = base();
    let mut feature = base.branch();
    feature.add_node("e").unwrap();
    feature.add_edge("e", "a", 2).unwrap();
    let feature = feature.commit("feature");
    let mut other = base.branch();
    other.set_weight("c", "d", 30).unwrap();
    other.apply_diff(&diff(&base, &feature).unwrap()).unwrap();
    let picked = other.commit("picked");
    assert_eq!(picked.weight("e", "a").unwrap(), 2);
    assert_eq!(picked.weight("c", "d").unwrap(), 30);
    // Reverting: apply the reverse change set.
    let mut revert = picked.branch();
    revert.apply_diff(&diff(&feature, &base).unwrap()).unwrap();
    let reverted = revert.commit("revert");
    let d = diff(&base, &reverted).unwrap();
    assert_eq!(d.weight_changes, vec![("c".into(), "d".into(), 3, 30)]);
    assert_eq!(d.len(), 1);
}

#[test]
fn malformed_change_sets_are_rejected_before_anything_changes() {
    let base = base();
    let mut g = base.branch();
    let dup_node = GraphDiff {
        added_nodes: vec!["x".into()],
        removed_nodes: vec!["x".into()],
        ..Default::default()
    };
    assert_eq!(
        g.apply_diff(&dup_node),
        Err(Error::DuplicateNode("x".into()))
    );
    let dup_edge = GraphDiff {
        added_edges: vec![("a".into(), "c".into(), 1)],
        removed_edges: vec![("a".into(), "c".into(), 1)],
        ..Default::default()
    };
    assert_eq!(
        g.apply_diff(&dup_edge),
        Err(Error::DuplicateEdge("a".into(), "c".into()))
    );
    let empty = GraphDiff {
        added_nodes: vec!["".into()],
        ..Default::default()
    };
    assert_eq!(g.apply_diff(&empty), Err(Error::EmptyNodeId));
    // A change set that removes a node but keeps an edge to it.
    let inconsistent = GraphDiff {
        removed_nodes: vec!["a".into()],
        weight_changes: vec![("a".into(), "b".into(), 1, 4)],
        ..Default::default()
    };
    let found = conflicts(g.apply_diff(&inconsistent).unwrap_err());
    assert!(
        found.contains(&Conflict::MissingEndpoint {
            u: "a".into(),
            v: "b".into(),
            node: "a".into()
        }),
        "{found:?}"
    );
    assert!(!g.has_uncommitted_edits());
    // Undirected change sets match either orientation.
    let mut u = Graph::undirected();
    u.add_nodes(["p", "q"]).unwrap();
    u.add_edge("q", "p", 1).unwrap();
    let ubase = u.commit("");
    let mut w = ubase.branch();
    w.apply_diff(&GraphDiff {
        weight_changes: vec![("p".into(), "q".into(), 1, 6)],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(w.weight("q", "p").unwrap(), 6);
}

// ------------------------------------------------------------------ randomized model check

/// One random valid edit applied to both the workspace and the model.
fn edit(rng: &mut Rng, g: &mut Graph, m: &mut Model, pool: &[String]) {
    let nodes: Vec<String> = m.nodes.iter().cloned().collect();
    match rng.below(6) {
        0 => {
            let n = rng.pick(pool).clone();
            if !m.nodes.contains(&n) {
                g.add_node(&n).unwrap();
                m.nodes.insert(n);
            }
        }
        1 if !nodes.is_empty() => {
            let n = rng.pick(&nodes).clone();
            g.remove_node(&n).unwrap();
            m.nodes.remove(&n);
            m.edges.retain(|(a, b), _| a != &n && b != &n);
        }
        2 | 3 if !nodes.is_empty() => {
            let (u, v) = (rng.pick(&nodes).clone(), rng.pick(&nodes).clone());
            let key = m.key(&u, &v);
            let w = rng.below(3);
            if m.edges.contains_key(&key) {
                g.set_weight(&u, &v, w).unwrap();
            } else {
                g.add_edge(&u, &v, w).unwrap();
            }
            m.edges.insert(key, w);
        }
        _ if !m.edges.is_empty() => {
            let keys: Vec<(String, String)> = m.edges.keys().cloned().collect();
            let (u, v) = rng.pick(&keys).clone();
            g.remove_edge(&u, &v).unwrap();
            m.edges.remove(&(u, v));
        }
        _ => {}
    }
}

/// Between one and `max_count` commits of random edits on a branch of `from`.
fn commits(
    rng: &mut Rng,
    from: &Snapshot,
    model: &Model,
    max_count: u64,
    pool: &[String],
) -> Vec<(Snapshot, Model)> {
    let count = 1 + rng.below(max_count) as usize;
    let mut g = from.branch();
    let mut m = model.clone();
    let mut out = Vec::new();
    for i in 0..count {
        for _ in 0..1 + rng.below(4) {
            edit(rng, &mut g, &mut m, pool);
        }
        out.push((g.commit(&format!("c{i}")), m.clone()));
    }
    out
}

#[test]
fn random_merges_match_the_three_way_model() {
    let mut outcomes = [0usize; 2];
    for directed in [true, false] {
        let mut rng = Rng::new(if directed { 7 } else { 8 });
        let pool: Vec<String> = (0..7).map(|i| format!("v{i:03}")).collect();
        for _ in 0..400 {
            let base_model = common::random_model(&mut rng, directed, 5, 8, 3);
            let root = base_model.build().commit("root");
            let history = commits(&mut rng, &root, &base_model, 2, &pool);
            let (lca, lca_model) = history.last().unwrap().clone();
            let ours = commits(&mut rng, &lca, &lca_model, 3, &pool);
            // `theirs` forks either at the common point or from inside `ours`' history, which
            // moves the lowest common ancestor.
            let (fork, fork_model) = if rng.below(3) == 0 {
                ours[0].clone()
            } else {
                (lca.clone(), lca_model.clone())
            };
            let theirs = commits(&mut rng, &fork, &fork_model, 3, &pool);
            let (o, om) = ours.last().unwrap();
            let (t, tm) = theirs.last().unwrap();
            assert_eq!(
                common_ancestor(o, t).unwrap(),
                fork.version_id(),
                "test setup"
            );
            for (a, am, b, bm) in [(o, om, t, tm), (t, tm, o, om)] {
                let expected = three_way(&fork_model, am, bm);
                match (merge(a, b, "m"), expected) {
                    (Ok(s), Some(model)) => {
                        assert_eq!(content(&s), model_content(&model));
                        assert_eq!(s.parent_id(), Some(a.version_id()));
                        outcomes[0] += 1;
                    }
                    (Err(Error::MergeConflict(c)), None) => {
                        assert!(!c.is_empty());
                        outcomes[1] += 1;
                    }
                    (got, want) => panic!(
                        "merge disagrees with the model: got {got:?}, model {want:?}\n\
                         base {fork_model:?}\nours {am:?}\ntheirs {bm:?}"
                    ),
                }
            }
        }
    }
    // Both outcomes are exercised substantially.
    assert!(
        outcomes[0] > 300 && outcomes[1] > 300,
        "clean merges / conflicts: {outcomes:?}"
    );
}
