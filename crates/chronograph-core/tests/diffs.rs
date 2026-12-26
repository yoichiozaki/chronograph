//! G2: structural diffs, differences of the indexes and version semantics.

mod common;

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;

use chronograph_core::{
    Components, ConnectivityOptions, CoreNumbers, Dominators, Error, Graph, GraphDiff, LocalIndex,
    MaxFlow, Result, ShortestPaths, Snapshot, SpanningForest, SsspOptions, StrongComponents,
    Triangles, UpdatePolicy, Value, ValueChange, diff, dominator_tree, minimum_spanning_forest,
    sssp,
};
use common::{Model, Rng, content, model_content, random_model};

fn s(x: &str) -> Arc<str> {
    Arc::from(x)
}

fn inverse(d: &GraphDiff) -> GraphDiff {
    GraphDiff {
        added_nodes: d.removed_nodes.clone(),
        removed_nodes: d.added_nodes.clone(),
        added_edges: d.removed_edges.clone(),
        removed_edges: d.added_edges.clone(),
        weight_changes: d
            .weight_changes
            .iter()
            .map(|(u, v, a, b)| (u.clone(), v.clone(), *b, *a))
            .collect(),
        ..GraphDiff::default()
    }
}

/// Applies a diff to a workspace (removals first, then additions, then reweights).
fn apply(g: &mut Graph, d: &GraphDiff) {
    for (u, v, _) in &d.removed_edges {
        g.remove_edge(u, v).unwrap();
    }
    for n in &d.removed_nodes {
        g.remove_node(n).unwrap();
    }
    g.add_nodes(d.added_nodes.iter().map(|n| &**n)).unwrap();
    g.add_edges(d.added_edges.iter().map(|(u, v, w)| (&**u, &**v, *w)))
        .unwrap();
    for (u, v, _, w) in &d.weight_changes {
        g.set_weight(u, v, *w).unwrap();
    }
}

fn base() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["A", "B", "C", "D", "E"]).unwrap();
    g.add_edges([("A", "B", 2), ("B", "C", 3), ("A", "C", 10), ("C", "D", 1)])
        .unwrap();
    g.commit("base")
}

#[test]
fn diff_with_self_is_empty_and_unrelated_lineages_are_rejected() {
    let b = base();
    assert!(diff(&b, &b).unwrap().is_empty());
    let other = base();
    assert_eq!(diff(&b, &other).unwrap_err(), Error::UnrelatedLineage);
}

#[test]
fn sibling_diff_and_inverse_symmetry() {
    let b = base();
    let mut left = b.branch();
    left.add_edge("A", "D", 1).unwrap();
    left.add_node("F").unwrap();
    let mut right = b.branch();
    right.remove_edge("B", "C").unwrap();
    right.set_weight("C", "D", 7).unwrap();
    let (l, r) = (left.commit("l"), right.commit("r"));
    let d = diff(&l, &r).unwrap();
    assert_eq!(d.added_nodes, Vec::<Arc<str>>::new());
    assert_eq!(d.removed_nodes, vec![s("F")]);
    assert_eq!(
        d.removed_edges,
        vec![(s("A"), s("D"), 1), (s("B"), s("C"), 3)]
    );
    assert_eq!(d.weight_changes, vec![(s("C"), s("D"), 1, 7)]);
    let back = diff(&r, &l).unwrap();
    assert_eq!(back, inverse(&d));
    // Ancestor and descendant in both directions.
    let down = diff(&b, &l).unwrap();
    assert_eq!(down.added_edges, vec![(s("A"), s("D"), 1)]);
    assert_eq!(diff(&l, &b).unwrap(), inverse(&down));
}

#[test]
fn multi_commit_diffs_report_net_effects() {
    let b = base();
    let mut g = b.branch();
    g.set_weight("A", "B", 5).unwrap();
    g.set_weight("A", "B", 6).unwrap(); // one change with first before, last after
    let v1 = g.commit("v1");
    g.remove_edge("C", "D").unwrap();
    g.add_node("X").unwrap();
    let v2 = g.commit("v2");
    g.add_edge("C", "D", 1).unwrap(); // restores the original edge
    g.set_weight("A", "B", 2).unwrap(); // restores the original weight
    g.add_edge("X", "A", 4).unwrap();
    let v3 = g.commit("v3");
    assert_eq!(
        diff(&b, &v1).unwrap().weight_changes,
        vec![(s("A"), s("B"), 2, 6)]
    );
    let d = diff(&b, &v3).unwrap();
    assert_eq!(d.added_nodes, vec![s("X")]);
    assert_eq!(d.added_edges, vec![(s("X"), s("A"), 4)]);
    assert!(
        d.removed_edges.is_empty() && d.weight_changes.is_empty() && d.removed_nodes.is_empty()
    );
    let d12 = diff(&v1, &v2).unwrap();
    assert_eq!(d12.removed_edges, vec![(s("C"), s("D"), 1)]);
    assert_eq!(d12.added_nodes, vec![s("X")]);
}

#[test]
fn net_zero_edits_produce_empty_diffs() {
    for directed in [true, false] {
        let mut g = Graph::new(directed);
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edge("a", "b", 3).unwrap();
        let v0 = g.commit("v0");
        let mut w = v0.branch();
        w.add_edge("b", "c", 1).unwrap();
        w.remove_edge("b", "c").unwrap();
        w.set_weight("a", "b", 9).unwrap();
        w.set_weight("a", "b", 3).unwrap();
        w.remove_node("c").unwrap();
        w.add_node("c").unwrap();
        w.add_node("d").unwrap();
        w.remove_node("d").unwrap();
        let v1 = w.commit("net zero");
        assert!(diff(&v0, &v1).unwrap().is_empty(), "directed={directed}");
        w.add_edge("a", "c", 2).unwrap();
        let v2 = w.commit("");
        w.remove_edge("c", "a")
            .map(|_| ())
            .unwrap_or_else(|_| w.remove_edge("a", "c").unwrap());
        let v3 = w.commit("");
        assert!(diff(&v0, &v3).unwrap().is_empty());
        assert_eq!(diff(&v1, &v2).unwrap().added_edges.len(), 1);
    }
}

#[test]
fn remove_and_restore_is_interpreted_by_final_membership() {
    let b = base();
    let mut g = b.branch();
    g.remove_node("C").unwrap();
    let cut = g.commit("cut");
    g.add_node("C").unwrap();
    let back = g.commit("back");
    assert_eq!(diff(&b, &cut).unwrap().removed_nodes, vec![s("C")]);
    let d = diff(&b, &back).unwrap();
    assert!(d.removed_nodes.is_empty() && d.added_nodes.is_empty());
    assert_eq!(
        d.removed_edges,
        vec![
            (s("A"), s("C"), 10),
            (s("B"), s("C"), 3),
            (s("C"), s("D"), 1)
        ]
    );
    assert_eq!(sssp(&back, "A").unwrap().distance_to("C").unwrap(), None);
    assert_eq!(sssp(&b, "A").unwrap().distance_to("C").unwrap(), Some(5));
}

#[test]
fn undirected_diff_output_is_canonical() {
    let mut g = Graph::undirected();
    g.add_nodes(["z", "m", "a"]).unwrap();
    let v0 = g.commit("");
    g.add_edge("z", "a", 1).unwrap();
    g.add_edge("m", "m", 2).unwrap();
    let v1 = g.commit("");
    let d = diff(&v0, &v1).unwrap();
    assert_eq!(
        d.added_edges,
        vec![(s("a"), s("z"), 1), (s("m"), s("m"), 2)]
    );
    assert_eq!(diff(&v1, &v0).unwrap().removed_edges, d.added_edges);
}

#[test]
fn snapshots_are_read_only_views_of_their_version() {
    let b = base();
    let before = content(&b);
    let mut g = b.branch();
    g.remove_node("A").unwrap();
    g.add_node("Q").unwrap();
    let _ = g.commit("mutated branch");
    let mut g2 = b.branch();
    g2.set_weight("B", "C", 100).unwrap();
    assert_eq!(content(&b), before);
    assert_eq!(b.weight("B", "C").unwrap(), 3);
}

/// Random version trees: every diff reconstructs its target and matches the model.
#[test]
fn random_version_trees_reconstruct_targets_from_diffs() {
    // Seed 71 reweights an arc whose reverse arc exists too.
    for seed in [2024, 71] {
        random_version_tree(seed);
    }
}

/// Draws one edit of nodes `names` and applies it to the model and the workspace if it is
/// possible and does not remove a node of `keep`.
fn random_edit(rng: &mut Rng, g: &mut Graph, model: &mut Model, names: &[String], keep: &[&str]) {
    let u = rng.pick(names).clone();
    let v = rng.pick(names).clone();
    match rng.below(6) {
        0 => {
            if model.nodes.insert(u.clone()) {
                g.add_node(&u).unwrap();
            }
        }
        1 => {
            if !keep.contains(&u.as_str()) && model.nodes.remove(&u) {
                g.remove_node(&u).unwrap();
                model.edges.retain(|(a, b), _| a != &u && b != &u);
            }
        }
        2 | 3 => {
            let key = model.key(&u, &v);
            if model.nodes.contains(&u)
                && model.nodes.contains(&v)
                && !model.edges.contains_key(&key)
            {
                let w = rng.below(9);
                g.add_edge(&u, &v, w).unwrap();
                model.edges.insert(key, w);
            }
        }
        4 => {
            let key = model.key(&u, &v);
            if model.edges.remove(&key).is_some() {
                g.remove_edge(&u, &v).unwrap();
            }
        }
        _ => {
            let key = model.key(&u, &v);
            if model.edges.contains_key(&key) {
                let w = rng.below(9);
                // The model's arc on directed graphs; undirected edges are named in the other
                // orientation on purpose.
                let (a, b) = if model.directed { (&u, &v) } else { (&v, &u) };
                g.set_weight(a, b, w).unwrap();
                model.edges.insert(key, w);
            }
        }
    }
}

fn random_version_tree(seed: u64) {
    let mut rng = Rng::new(seed);
    let names: Vec<String> = (0..10).map(|i| format!("n{i}")).collect();
    for directed in [true, false] {
        let mut m = Model::new(directed);
        for i in 0..8 {
            m.nodes.insert(format!("n{i}"));
        }
        let root = m.build().commit("root");
        let mut history: Vec<(Snapshot, Model)> = vec![(root, m)];
        for step in 0..120 {
            let (parent, model) = history[rng.below(history.len() as u64) as usize].clone();
            let mut g = parent.branch();
            let mut model = model.clone();
            let edits = 1 + rng.below(4);
            for _ in 0..edits {
                random_edit(&mut rng, &mut g, &mut model, &names, &[]);
            }
            let snap = g.commit(&format!("step {step}"));
            assert_eq!(content(&snap), model_content(&model));
            history.push((snap, model));
            // Compare against a random earlier version and check reconstruction both ways.
            let (old, old_model) = history[rng.below(history.len() as u64) as usize].clone();
            let (new, new_model) = history.last().unwrap().clone();
            let d = diff(&old, &new).unwrap();
            assert_eq!(diff(&new, &old).unwrap(), inverse(&d));
            let mut rebuilt = old.branch();
            apply(&mut rebuilt, &d);
            assert_eq!(
                content(&rebuilt.commit("rebuilt")),
                model_content(&new_model)
            );
            let mut reverse = new.branch();
            apply(&mut reverse, &diff(&new, &old).unwrap());
            assert_eq!(
                content(&reverse.commit("reverse")),
                model_content(&old_model)
            );
        }
    }
}

#[test]
fn distance_diffs_between_siblings_and_ancestors() {
    let b = base();
    let p = sssp(&b, "A").unwrap();
    let mut left = b.branch();
    left.add_edge("A", "D", 1).unwrap();
    let mut right = b.branch();
    right.remove_edge("B", "C").unwrap();
    let (l, r) = (left.commit("a"), right.commit("b"));
    let (x, y) = (p.at(&l).unwrap(), p.at(&r).unwrap());
    assert_eq!(p.diff(&x).unwrap(), vec![(s("D"), Some(6), Some(1))]);
    assert_eq!(
        p.diff(&y).unwrap(),
        vec![(s("C"), Some(5), Some(10)), (s("D"), Some(6), Some(11))]
    );
    // Siblings: both directions; witness-only changes are not reported.
    assert_eq!(
        x.diff(&y).unwrap(),
        vec![(s("C"), Some(5), Some(10)), (s("D"), Some(1), Some(11))]
    );
    assert_eq!(
        y.diff(&x).unwrap(),
        vec![(s("C"), Some(10), Some(5)), (s("D"), Some(11), Some(1))]
    );
    assert!(p.diff(&p).unwrap().is_empty());
    // Disconnection and reconnection.
    let mut cut = b.branch();
    cut.remove_edge("C", "D").unwrap();
    let cut = cut.commit("cut");
    let z = p.at(&cut).unwrap();
    assert_eq!(p.diff(&z).unwrap(), vec![(s("D"), Some(6), None)]);
    let mut again = cut.branch();
    again.add_edge("B", "D", 9).unwrap();
    let again = z.at(&again.commit("reconnect")).unwrap();
    assert_eq!(z.diff(&again).unwrap(), vec![(s("D"), None, Some(11))]);
    // Different source or lineage is rejected.
    let q = sssp(&b, "B").unwrap();
    assert!(matches!(
        p.diff(&q).unwrap_err(),
        Error::SourceMismatch { .. }
    ));
    let foreign = sssp(&base(), "A").unwrap();
    assert_eq!(p.diff(&foreign).unwrap_err(), Error::UnrelatedLineage);
}

/// The nodes that both maps have with different values, in ID order.
fn changed<T: PartialEq + Clone>(
    old: &BTreeMap<String, T>,
    new: &BTreeMap<String, T>,
) -> Vec<ValueChange<T>> {
    old.iter()
        .filter_map(|(n, x)| Some((n, x, new.get(n)?)))
        .filter(|(_, x, y)| x != y)
        .map(|(n, x, y)| (s(n), x.clone(), y.clone()))
        .collect()
}

/// Moves an index along the branches of a random version tree and compares its differences, in
/// both directions, between every version and its parent and between arbitrary versions with the
/// differences of `answers`: what the index should say, computed without it.
fn follow<I, A, C: PartialEq + Debug>(
    directed: bool,
    build: impl Fn(&Snapshot) -> Result<I>,
    at: impl Fn(&I, &Snapshot) -> Result<I>,
    difference: impl Fn(&I, &I) -> Result<Vec<C>>,
    answers: impl Fn(&Snapshot, &Model) -> A,
    expected: impl Fn(&A, &A) -> Vec<C>,
) {
    let mut rng = Rng::new(460);
    let names: Vec<String> = (0..20).map(|i| format!("v{i:03}")).collect();
    let model = random_model(&mut rng, directed, 17, 21, 9);
    let root = model.build().commit("root");
    let mut versions = vec![(
        build(&root).unwrap(),
        answers(&root, &model),
        root.clone(),
        model,
    )];
    let (mut changes, mut unchanged) = (0, 0);
    for _ in 0..80 {
        let parent = rng.below(versions.len() as u64) as usize;
        let (index, _, snapshot, model) = &versions[parent];
        let (mut g, mut model) = (snapshot.branch(), model.clone());
        for _ in 0..1 + rng.below(4) {
            random_edit(&mut rng, &mut g, &mut model, &names, &["v000", "v001"]);
        }
        let next = g.commit("");
        let moved = at(index, &next).unwrap();
        let answer = answers(&next, &model);
        versions.push((moved, answer, next, model));
        let (new, new_answer, ..) = versions.last().unwrap();
        for old in [parent, rng.below(versions.len() as u64) as usize] {
            let (old, old_answer, ..) = &versions[old];
            let expect = expected(old_answer, new_answer);
            assert_eq!(difference(old, new).unwrap(), expect);
            assert_eq!(
                difference(new, old).unwrap(),
                expected(new_answer, old_answer)
            );
            changes += expect.len();
            unchanged += usize::from(expect.is_empty());
        }
    }
    assert!(changes > 40 && unchanged > 5, "{changes} {unchanged}");
    let foreign = build(&versions[0].3.build().commit("same content")).unwrap();
    assert_eq!(
        difference(&versions[0].0, &foreign).unwrap_err(),
        Error::UnrelatedLineage
    );
}

#[test]
fn index_differences_equal_the_differences_of_the_answers() {
    type Values<T> = BTreeMap<String, T>;
    // The names of the components, given as sorted lists.
    fn first_members(components: Vec<Vec<String>>) -> Values<Arc<str>> {
        let named = |c: Vec<String>| {
            let name = s(&c[0]);
            c.into_iter().map(move |n| (n, name.clone()))
        };
        components.into_iter().flat_map(named).collect()
    }
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        for directed in [true, false] {
            follow(
                directed,
                |v| ShortestPaths::build_with(v, "v000", SsspOptions::new().with_policy(policy)),
                ShortestPaths::at,
                ShortestPaths::diff,
                |_, m| m.distances("v000"),
                changed,
            );
            follow(
                directed,
                |v| Dominators::build_with(v, "v000", policy),
                Dominators::at,
                Dominators::diff,
                |v, m| {
                    let mut idom: Values<Option<Arc<str>>> =
                        m.nodes.iter().map(|n| (n.clone(), None)).collect();
                    let tree = dominator_tree(v, "v000").unwrap();
                    idom.extend(tree.into_iter().map(|(n, d)| (n.to_string(), Some(d))));
                    idom
                },
                changed,
            );
            follow(
                directed,
                |v| MaxFlow::build_with(v, "v000", "v001", policy),
                MaxFlow::at,
                MaxFlow::diff,
                |_, m| {
                    let (_, side) = m.max_flow("v000", "v001");
                    m.nodes
                        .iter()
                        .map(|n| (n.clone(), side.contains(n)))
                        .collect()
                },
                changed,
            );
            let options = ConnectivityOptions::new().with_policy(policy);
            follow(
                directed,
                |v| Components::build_with(v, options.with_weak(directed)),
                Components::at,
                Components::diff,
                |_, m| {
                    let component = |n: &String| m.component(n).into_iter().collect();
                    first_members(m.nodes.iter().map(component).collect())
                },
                changed,
            );
        }
        follow(
            true,
            |v| StrongComponents::build_with(v, policy),
            StrongComponents::at,
            StrongComponents::diff,
            |_, m| first_members(m.strong_components()),
            changed,
        );
        follow(
            false,
            |v| Triangles::build_with(v, policy),
            Triangles::at,
            Triangles::diff,
            |_, m| m.triangles().1,
            changed,
        );
        follow(
            false,
            |v| CoreNumbers::build_with(v, policy),
            CoreNumbers::at,
            CoreNumbers::diff,
            |_, m| m.core_numbers(),
            changed,
        );
        follow(
            false,
            |v| SpanningForest::build_with(v, policy),
            SpanningForest::at,
            SpanningForest::diff,
            |v, _| -> BTreeMap<_, u64> {
                let forest = minimum_spanning_forest(v).unwrap();
                forest.into_iter().map(|(a, b, w)| ((a, b), w)).collect()
            },
            |old, new| {
                let edges: std::collections::BTreeSet<_> = old.keys().chain(new.keys()).collect();
                let weights = |e| (old.get(e).copied(), new.get(e).copied());
                let row = |e: &(Arc<str>, Arc<str>), (x, y)| (e.0.clone(), e.1.clone(), x, y);
                edges
                    .into_iter()
                    .filter(|e| old.get(e) != new.get(e))
                    .map(|e| row(e, weights(e)))
                    .collect()
            },
        );
    }
    let degree = |v: &Snapshot, n: &str| Ok::<_, Error>(Value::Int(v.neighbors(n)?.len() as i64));
    follow(
        false,
        |v| LocalIndex::build(v, 1, degree),
        |index, v| index.at(v, degree),
        LocalIndex::diff,
        |_, m| -> Values<Value> {
            let count = |n: &String| Value::Int(m.out_sorted(n).len() as i64);
            m.nodes.iter().map(|n| (n.clone(), count(n))).collect()
        },
        changed,
    );
}

#[test]
fn indexes_of_different_roots_or_ends_are_not_compared() {
    let v = base();
    let flow = |s: &str, t: &str| MaxFlow::build(&v, s, t).unwrap();
    let mismatch = |left: &str, right: &str| Error::SourceMismatch {
        left: left.into(),
        right: right.into(),
    };
    assert_eq!(
        flow("A", "D").diff(&flow("B", "D")).unwrap_err(),
        mismatch("A", "B")
    );
    assert_eq!(
        flow("A", "D")
            .diff(&flow("A", "C"))
            .unwrap_err()
            .to_string(),
        "indexes do not match: different sinks (\"D\" vs \"C\")"
    );
    let [a, b] = ["A", "B"].map(|root| Dominators::build(&v, root).unwrap());
    assert_eq!(b.diff(&a).unwrap_err(), mismatch("B", "A"));
}
