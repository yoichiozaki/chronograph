//! Multigraphs: parallel edges against a model, projections, guards, merges at the level of
//! parallel edges, history operations, serialization, digests and the algorithm library.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::algorithms::{dijkstra_path_length, earliest_arrival_times, time_window};
use chronograph_core::{
    Attrs, Conflict, Error, Graph, GraphDiff, ParallelEdge, Repository, Snapshot, Value, amend,
    diff, merge, rebase, revert, sssp,
};
use common::Rng;

const IDS: [&str; 4] = ["a", "b", "c", "d"];
const KEYS: [&str; 3] = ["x", "y", "z"];

/// Parallel edges by (canonical pair, key): weight and one integer attribute, 0 for none.
type MultiModel = BTreeMap<(String, String, String), (u64, i64)>;

fn pair(directed: bool, u: &str, v: &str) -> (String, String) {
    if directed || u <= v {
        (u.into(), v.into())
    } else {
        (v.into(), u.into())
    }
}

fn attrs(tag: i64) -> Vec<(&'static str, Value)> {
    let tagged = (tag != 0).then_some(("tag", Value::Int(tag)));
    tagged.into_iter().collect()
}

fn observed(s: &Snapshot) -> MultiModel {
    s.parallel_edges()
        .unwrap()
        .into_iter()
        .map(|e| {
            let tag = e.attrs.get("tag").map_or(0, |t| t.as_i64().unwrap());
            assert_eq!(e.attrs.len(), usize::from(tag != 0));
            (
                (e.u.to_string(), e.v.to_string(), e.key.to_string()),
                (e.weight, tag),
            )
        })
        .collect()
}

/// The projection a model implies: one edge per connected pair with the smallest weight.
fn projection(model: &MultiModel) -> Vec<(String, String, u64)> {
    let mut out: BTreeMap<(String, String), u64> = BTreeMap::new();
    for ((u, v, _), (w, _)) in model {
        let e = out.entry((u.clone(), v.clone())).or_insert(*w);
        *e = (*e).min(*w);
    }
    out.into_iter().map(|((u, v), w)| (u, v, w)).collect()
}

fn check(s: &Snapshot, model: &MultiModel) {
    assert!(s.is_multigraph());
    assert_eq!(&observed(s), model);
    let edges: Vec<(String, String, u64)> = s
        .edges()
        .into_iter()
        .map(|(u, v, w)| (u.to_string(), v.to_string(), w))
        .collect();
    assert_eq!(edges, projection(model));
    assert_eq!(s.parallel_edge_count().unwrap(), model.len());
    let back = Snapshot::from_bytes(&s.to_bytes()).unwrap();
    assert!(back.is_multigraph());
    assert_eq!(&observed(&back), model);
    assert_eq!(back.content_digest(), s.content_digest());
    assert_eq!(back.to_bytes(), s.to_bytes());
}

/// A parallel edge of a batch: endpoints, key, weight and the integer attribute.
type NewEdge<'a> = (&'a str, &'a str, Option<&'a str>, u64, i64);

/// The documented meaning of a batch: the edges added one after the other, with the first unused
/// number from the pair's count on as an automatic key. `None` if a key is taken.
fn add_all(
    model: &MultiModel,
    directed: bool,
    edges: &[NewEdge<'_>],
) -> Option<(MultiModel, Vec<String>)> {
    let (mut out, mut keys) = (model.clone(), Vec::new());
    for &(u, v, key, w, tag) in edges {
        let (pu, pv) = pair(directed, u, v);
        let used: Vec<&String> = out
            .keys()
            .filter(|(a, b, _)| (a, b) == (&pu, &pv))
            .map(|(_, _, k)| k)
            .collect();
        let key = match key {
            Some(k) => k.to_string(),
            None => (used.len()..)
                .map(|n| n.to_string())
                .find(|k| !used.contains(&k))
                .unwrap(),
        };
        if used.contains(&&key) {
            return None;
        }
        out.insert((pu, pv, key.clone()), (w, tag));
        keys.push(key);
    }
    Some((out, keys))
}

/// An edge of a batch as `add_parallel_edges` takes it.
type Item<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    u64,
    Vec<(&'static str, Value)>,
);

fn with_attrs<'a>(edges: &[NewEdge<'a>]) -> Vec<Item<'a>> {
    edges
        .iter()
        .map(|&(u, v, k, w, tag)| (u, v, k, w, attrs(tag)))
        .collect()
}

/// One random edit of the workspace and the model (edits that fail must change nothing).
fn random_edit(rng: &mut Rng, g: &mut Graph, model: &mut MultiModel) {
    let directed = g.is_directed();
    let (u, v) = (*rng.pick(&IDS), *rng.pick(&IDS));
    let (pu, pv) = pair(directed, u, v);
    let key = *rng.pick(&KEYS);
    let w = rng.below(6);
    let tag = rng.below(3) as i64;
    let full = (pu.clone(), pv.clone(), key.to_string());
    match rng.below(7) {
        0 | 1 => {
            let explicit = rng.below(2) == 0;
            let got = g.add_parallel_edge(u, v, explicit.then_some(key), w, attrs(tag));
            if explicit {
                if let std::collections::btree_map::Entry::Vacant(e) = model.entry(full) {
                    assert_eq!(&*got.unwrap(), key);
                    e.insert((w, tag));
                } else {
                    assert!(matches!(got, Err(Error::ParallelEdgeExists { .. })));
                }
            } else {
                let key = got.unwrap();
                let used = model
                    .keys()
                    .filter(|(a, b, _)| (a, b) == (&pu, &pv))
                    .count();
                assert!(key.parse::<usize>().unwrap() >= used);
                assert!(model.insert((pu, pv, key.to_string()), (w, tag)).is_none());
            }
        }
        2 => match g.remove_parallel_edge(u, v, key) {
            Ok(()) => assert!(model.remove(&full).is_some()),
            Err(Error::ParallelEdgeNotFound { .. }) => assert!(!model.contains_key(&full)),
            Err(e) => panic!("{e:?}"),
        },
        3 => match g.set_parallel_edge(u, v, key, w, attrs(tag)) {
            Ok(()) => assert!(model.insert(full, (w, tag)).is_some()),
            Err(Error::ParallelEdgeNotFound { .. }) => assert!(!model.contains_key(&full)),
            Err(e) => panic!("{e:?}"),
        },
        4 | 5 => {
            // Few pairs, so that many edges of a batch share one, in both orientations.
            let ends = [u, v];
            let edges: Vec<NewEdge<'_>> = (0..rng.below(8))
                .map(|_| {
                    let (a, b) = (*rng.pick(&ends), *rng.pick(&ends));
                    let key = [None, None, None, None, Some("2"), Some("4"), Some(key)];
                    let w = if rng.below(9) == 0 {
                        u64::MAX
                    } else {
                        rng.below(6)
                    };
                    (a, b, *rng.pick(&key), w, rng.below(3) as i64)
                })
                .collect();
            let got = g.add_parallel_edges(with_attrs(&edges));
            match add_all(model, directed, &edges) {
                Some((after, keys)) => {
                    let got = got.unwrap();
                    assert_eq!(got.iter().map(|k| &**k).collect::<Vec<_>>(), keys);
                    *model = after;
                }
                None => assert!(matches!(got, Err(Error::ParallelEdgeExists { .. }))),
            }
        }
        _ => {
            // Removing a node removes its parallel edges; re-adding it starts without any.
            g.remove_node(u).unwrap();
            g.add_node(u).unwrap();
            model.retain(|(a, b, _), _| a != u && b != u);
        }
    }
}

#[test]
fn random_edits_match_the_model() {
    for seed in 0..40 {
        let mut rng = Rng::new(seed);
        let mut g = Graph::new_multi(seed % 2 == 0);
        g.add_nodes(IDS).unwrap();
        let mut model = MultiModel::new();
        for _ in 0..12 {
            for _ in 0..1 + rng.below(5) {
                random_edit(&mut rng, &mut g, &mut model);
            }
            check(&g.commit(""), &model);
        }
    }
}

#[test]
fn single_edge_methods_and_kinds_are_checked() {
    let mut g = Graph::new_multi(false);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", None, 3, attrs(0)).unwrap();
    let refused = [
        g.add_edge("a", "a", 1),
        g.add_edges([("a", "a", 1)]),
        g.remove_edge("a", "b"),
        g.remove_edges([("a", "b")]),
        g.set_weight("a", "b", 1),
        g.set_weights([("a", "b", 1)]),
        g.set_edge_attr("a", "b", "k", 1),
        g.remove_edge_attr("a", "b", "0"),
    ];
    for r in refused {
        assert!(matches!(r, Err(Error::RequiresSimpleGraph)), "{r:?}");
    }
    let s = g.commit("");
    assert_eq!(s.weight("b", "a").unwrap(), 3);
    assert_eq!(
        s.parallel_edges_between("b", "a").unwrap()[0].u.as_ref(),
        "a"
    );
    assert!(matches!(
        s.parallel_edges_between("a", "zzz"),
        Err(Error::NodeNotFound(_))
    ));
    assert!(matches!(
        s.parallel_edge("a", "b", "9"),
        Err(Error::ParallelEdgeNotFound { .. })
    ));
    let mut simple = Graph::directed();
    simple.add_nodes(["a", "b"]).unwrap();
    assert!(matches!(
        simple.add_parallel_edge("a", "b", None, 1, attrs(0)),
        Err(Error::RequiresMultigraph)
    ));
    let plain = simple.commit("");
    assert!(matches!(
        plain.parallel_edges(),
        Err(Error::RequiresMultigraph)
    ));
    assert!(matches!(
        chronograph_core::diff_by_content(&s, &plain),
        Err(Error::RequiresMultigraph | Error::DirectednessMismatch)
    ));
    // Attribute values nest two levels less inside a record; failed edits change nothing.
    let mut deep = Value::Int(0);
    for _ in 0..31 {
        deep = Value::from(vec![deep]);
    }
    let before = s.to_bytes();
    let error = g
        .add_parallel_edge("a", "b", None, 1, [("deep", deep)])
        .unwrap_err();
    assert!(
        matches!(error, Error::InvalidArgument(ref message) if message.contains("30 levels")),
        "{error}"
    );
    assert!(
        g.add_parallel_edge(
            "a",
            "b",
            None,
            1,
            [("k", Value::Int(1)), ("k", Value::Int(2))]
        )
        .is_err()
    );
    assert_eq!(g.commit("").to_bytes(), before);
    // Huge weights survive the record encoding.
    g.add_parallel_edge("a", "b", Some("huge"), u64::MAX, attrs(1))
        .unwrap();
    let s = g.commit("");
    assert_eq!(s.parallel_edge("a", "b", "huge").unwrap().weight, u64::MAX);
    assert_eq!(s.weight("a", "b").unwrap(), 3);
    check(&Snapshot::from_bytes(&s.to_bytes()).unwrap(), &observed(&s));
}

#[test]
fn a_rejected_batch_reports_its_first_invalid_edge_and_changes_nothing() {
    let mut deep = Value::Int(0);
    for _ in 0..31 {
        deep = Value::from(vec![deep]);
    }
    for directed in [true, false] {
        let mut g = Graph::new_multi(directed);
        g.add_nodes(["a", "b"]).unwrap();
        g.add_parallel_edge("a", "b", Some("k"), 3, attrs(0))
            .unwrap();
        let base = g.commit("base");
        let pending = || {
            let mut w = base.branch();
            w.add_node("c").unwrap();
            w.add_parallel_edge("b", "c", None, 5, attrs(1)).unwrap();
            w.remove_parallel_edge("a", "b", "k").unwrap();
            w
        };
        let expected = pending().commit("").to_bytes();
        let ok = [
            ("a", "b", None, 1, attrs(2)),
            ("c", "a", Some("n"), 1, attrs(2)),
        ];
        let bad = [
            ("c", "a", Some("n"), 9, attrs(2)),
            ("b", "c", Some("0"), 9, attrs(2)),
            ("a", "gone", None, 9, attrs(2)),
            ("gone", "a", None, 9, attrs(2)),
            ("a", "b", None, 9, vec![("deep", deep.clone())]),
            ("a", "b", None, 9, vec![("null", Value::Null)]),
            (
                "a",
                "b",
                None,
                9,
                vec![("x", Value::Int(1)), ("x", Value::Int(1))],
            ),
        ];
        for (i, first) in bad.iter().enumerate() {
            // The error of adding the edges one at a time, whatever follows the first invalid one.
            let later = &bad[(i + 1) % bad.len()];
            let batch: Vec<_> = ok.iter().chain([first, later]).cloned().collect();
            let mut single = pending();
            let error = batch
                .iter()
                .cloned()
                .find_map(|(u, v, k, w, a)| single.add_parallel_edge(u, v, k, w, a).err())
                .unwrap();
            let mut w = pending();
            assert_eq!(w.add_parallel_edges(batch), Err(error), "{i}");
            let after = w.commit("");
            assert_eq!(after.to_bytes(), expected, "{i}");
            assert_eq!(diff(&base, &after), diff(&base, &pending().commit("")));
        }
    }
    let none: [NewEdge<'_>; 0] = [];
    let mut g = Graph::new_multi(true);
    assert_eq!(g.add_parallel_edges(with_attrs(&none)), Ok(Vec::new()));
    assert!(!g.has_uncommitted_edits());
    assert_eq!(
        Graph::directed().add_parallel_edges(with_attrs(&none)),
        Err(Error::RequiresMultigraph)
    );
}

#[test]
fn equal_parallel_edges_of_an_import_share_their_records() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(IDS).unwrap();
    // The first two follow each other: how far a reader looks back is not promised.
    g.add_parallel_edges([
        ("a", "b", Some("x"), 1, attrs(0)),
        ("a", "c", Some("x"), 1, attrs(0)),
        ("c", "a", Some("x"), 2, attrs(0)),
        ("d", "a", Some("x"), 1, attrs(3)),
        ("d", "b", Some("x"), 1, attrs(0)),
        ("d", "b", Some("y"), 1, attrs(0)),
    ])
    .unwrap();
    let s = g.commit("import");
    let copy = Snapshot::from_bytes(&s.to_bytes()).unwrap();
    for s in [&s, &copy] {
        let map = |u: &str, v: &str| s.edge_attrs(u, v).unwrap();
        assert!(Arc::ptr_eq(&map("a", "b"), &map("a", "c")));
        for (u, v) in [("c", "a"), ("d", "a"), ("d", "b")] {
            assert!(!Arc::ptr_eq(&map("a", "b"), &map(u, v)), "{u} {v}");
        }
        // Changing one of them leaves the others as they are.
        let mut model = observed(s);
        let mut w = s.branch();
        w.set_parallel_edge("a", "b", "x", 4, attrs(2)).unwrap();
        w.add_parallel_edge("a", "c", None, 5, attrs(0)).unwrap();
        w.remove_parallel_edge("d", "b", "x").unwrap();
        model.insert(("a".into(), "b".into(), "x".into()), (4, 2));
        model.insert(("a".into(), "c".into(), "1".into()), (5, 0));
        model.remove(&("d".into(), "b".into(), "x".into()));
        check(&w.commit("changed"), &model);
        assert_eq!(s.to_bytes(), copy.to_bytes());
    }
}

/// Three-way rule per parallel edge; `None` if some parallel edge conflicts.
fn three_way(base: &MultiModel, ours: &MultiModel, theirs: &MultiModel) -> Option<MultiModel> {
    let mut keys: Vec<_> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    keys.sort();
    keys.dedup();
    let mut out = MultiModel::new();
    for k in keys {
        let (b, o, t) = (base.get(k), ours.get(k), theirs.get(k));
        let value = if o == b {
            t
        } else if t == b || o == t {
            o
        } else {
            return None;
        };
        if let Some(v) = value {
            out.insert(k.clone(), *v);
        }
    }
    Some(out)
}

#[test]
fn merges_combine_parallel_edges_key_by_key() {
    let (mut merged, mut conflicted) = (0, 0);
    for seed in 0..300 {
        let mut rng = Rng::new(1000 + seed);
        let mut g = Graph::new_multi(seed % 2 == 1);
        g.add_nodes(IDS).unwrap();
        let mut base_model = MultiModel::new();
        for _ in 0..rng.below(6) {
            let (u, v, k) = (*rng.pick(&IDS), *rng.pick(&IDS), *rng.pick(&KEYS));
            if g.add_parallel_edge(u, v, Some(k), rng.below(5), attrs(0))
                .is_ok()
            {
                let (pu, pv) = pair(g.is_directed(), u, v);
                base_model.insert((pu, pv, k.into()), (0, 0));
            }
        }
        let base = g.commit("base");
        base_model = observed(&base);
        let side = |rng: &mut Rng| {
            let mut w = base.branch();
            let mut model = base_model.clone();
            for _ in 0..2 + rng.below(6) {
                // No node removals: every conflict is then a parallel-edge conflict.
                let (u, v, k) = (*rng.pick(&IDS), *rng.pick(&IDS), *rng.pick(&KEYS));
                let full = {
                    let (pu, pv) = pair(w.is_directed(), u, v);
                    (pu, pv, k.to_string())
                };
                let (wt, tag) = (rng.below(5), rng.below(2) as i64);
                match rng.below(3) {
                    0 if w.add_parallel_edge(u, v, Some(k), wt, attrs(tag)).is_ok() => {
                        model.insert(full, (wt, tag));
                    }
                    1 if w.remove_parallel_edge(u, v, k).is_ok() => {
                        model.remove(&full);
                    }
                    2 if w.set_parallel_edge(u, v, k, wt, attrs(tag)).is_ok() => {
                        model.insert(full, (wt, tag));
                    }
                    _ => {}
                }
            }
            (w.commit("side"), model)
        };
        let (ours, ours_model) = side(&mut rng);
        let (theirs, theirs_model) = side(&mut rng);
        match (
            merge(&ours, &theirs, "merge"),
            three_way(&base_model, &ours_model, &theirs_model),
        ) {
            (Ok(m), Some(expected)) => {
                check(&m, &expected);
                merged += 1;
            }
            (Err(Error::MergeConflict(conflicts)), None) => {
                assert!(
                    conflicts
                        .iter()
                        .all(|c| matches!(c, Conflict::Attribute { v: Some(_), .. }))
                );
                conflicted += 1;
            }
            (got, expected) => panic!("seed {seed}: {got:?} vs {expected:?}"),
        }
    }
    assert!(merged > 100 && conflicted > 10, "{merged} {conflicted}");
}

#[test]
fn node_removal_conflicts_with_a_new_parallel_edge() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", Some("k"), 1, attrs(0))
        .unwrap();
    let base = g.commit("base");
    let mut ours = base.branch();
    ours.add_parallel_edge("a", "b", Some("new"), 2, attrs(0))
        .unwrap();
    let mut theirs = base.branch();
    theirs.remove_node("b").unwrap();
    let err = merge(&ours.commit("ours"), &theirs.commit("theirs"), "m").unwrap_err();
    assert!(
        matches!(&err, Error::MergeConflict(c) if c.iter().any(|c| matches!(c, Conflict::NodeInUse { .. }))),
        "{err:?}"
    );
    // Without the new parallel edge the removal merges, taking the old one with it.
    let mut ours = base.branch();
    ours.add_node("c").unwrap();
    let m = merge(&ours.commit("ours"), &theirs.commit("theirs"), "m").unwrap();
    assert!(!m.has_node("b") && m.has_node("c"));
    assert_eq!(m.parallel_edge_count().unwrap(), 0);
}

#[test]
fn history_operations_work_on_parallel_edges() {
    let mut g = Graph::new_multi(false);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", Some("rail"), 5, attrs(1))
        .unwrap();
    let v1 = g.commit("v1");
    g.add_parallel_edge("a", "b", Some("road"), 3, attrs(2))
        .unwrap();
    let v2 = g.commit("v2");
    g.set_parallel_edge("b", "a", "rail", 1, attrs(3)).unwrap();
    let v3 = g.commit("v3");
    g.remove_parallel_edge("a", "b", "road").unwrap();
    let v4 = g.commit("v4");
    assert_eq!(
        [&v1, &v2, &v3, &v4].map(|s| s.weight("a", "b").unwrap()),
        [5, 3, 1, 1]
    );
    let history = v4.parallel_edge_history("a", "b", "road").unwrap();
    let ids: Vec<_> = history.iter().map(|e| e.0).collect();
    assert_eq!(ids, [v2.version_id(), v4.version_id()]);
    assert_eq!(history[0].2.as_ref().unwrap().0, 3);
    assert!(history[1].2.is_none());
    // Revert re-adds the removed parallel edge; diffs list parallel edges as records.
    let reverted = revert(&v4, v4.version_id(), "undo").unwrap();
    assert_eq!(reverted.parallel_edges().unwrap().len(), 2);
    assert_eq!(reverted.weight("a", "b").unwrap(), 1);
    let d = diff(&v1, &v2).unwrap();
    assert_eq!(d.edge_attr_changes.len(), 1);
    assert_eq!(d.weight_changes, vec![("a".into(), "b".into(), 5, 3)]);
    // Rebase replays parallel-edge commits; amend corrects the past.
    let mut side = v1.branch();
    side.add_parallel_edge("a", "b", Some("ferry"), 9, attrs(4))
        .unwrap();
    let rebased = rebase(&side.commit("ferry"), &v4).unwrap();
    assert_eq!(rebased.parallel_edges().unwrap().len(), 2);
    let fix = GraphDiff {
        edge_attr_changes: vec![(
            "a".into(),
            "b".into(),
            "air".into(),
            None,
            Some(record(2, 5)),
        )],
        ..GraphDiff::default()
    };
    let amended = amend(&v4, v1.version_id(), &fix, "air").unwrap();
    assert_eq!(amended.parallel_edge("a", "b", "air").unwrap().weight, 2);
    assert_eq!(amended.weight("a", "b").unwrap(), 1);
    // Change sets must speak in records.
    let mut w = v4.branch();
    let bad = GraphDiff {
        edge_attr_changes: vec![(
            "a".into(),
            "b".into(),
            "k".into(),
            None,
            Some(Value::Int(1)),
        )],
        ..GraphDiff::default()
    };
    assert!(matches!(w.apply_diff(&bad), Err(Error::InvalidArgument(_))));
    let bare = GraphDiff {
        weight_changes: vec![("a".into(), "b".into(), 1, 7)],
        ..GraphDiff::default()
    };
    assert!(matches!(
        w.apply_diff(&bare),
        Err(Error::InvalidArgument(_))
    ));
}

fn record(weight: u64, tag: i64) -> Value {
    let inner: Attrs = attrs(tag).into_iter().map(|(k, x)| (k.into(), x)).collect();
    let mut m = Attrs::new();
    m.insert("attrs".into(), Value::Map(Arc::new(inner)));
    m.insert("weight".into(), Value::Int(weight as i64));
    Value::Map(Arc::new(m))
}

/// A record of weight 1 whose only attribute is `x`.
fn record_of(x: Value) -> Value {
    let mut inner = Attrs::new();
    inner.insert("x".into(), x);
    let mut m = Attrs::new();
    m.insert("attrs".into(), Value::from(inner));
    m.insert("weight".into(), Value::Int(1));
    Value::from(m)
}

#[test]
fn parallel_edge_attributes_are_never_null() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let mut w = base.branch();
    w.add_parallel_edge("a", "b", Some("k"), 1, attrs(0))
        .unwrap();
    let invalid = |r: Result<(), Error>| matches!(r, Err(Error::InvalidArgument(_)));
    assert!(invalid(
        w.add_parallel_edge("a", "b", Some("n"), 1, [("x", Value::Null)])
            .map(drop)
    ));
    // Change sets: a null attribute in the record before or after a change.
    let null = record_of(Value::Null);
    for (before, after) in [(None, Some(null.clone())), (Some(null.clone()), None)] {
        let change = GraphDiff {
            edge_attr_changes: vec![("a".into(), "b".into(), "n".into(), before, after)],
            ..GraphDiff::default()
        };
        assert!(invalid(w.apply_diff(&change)));
    }
    let tip = w.commit("tip");
    assert_eq!(tip.parallel_edge_count().unwrap(), 1);
    assert!(diff(&base, &tip).unwrap().edge_attr_changes.len() == 1);
    // Snapshot decoding: the same record in a version-2 multigraph snapshot.
    let forge = |record: Value| {
        let mut s = Graph::directed();
        s.add_nodes(["a", "b"]).unwrap();
        s.add_edge("a", "b", 1).unwrap();
        s.set_edge_attr("a", "b", "k", record).unwrap();
        as_multigraph(&s.commit("").to_bytes())
    };
    assert!(matches!(
        Snapshot::from_bytes(&forge(null)),
        Err(Error::InvalidFormat(_))
    ));
    // Nulls inside a list or map attribute are values like any other.
    let mut map = Attrs::new();
    map.insert("inner".into(), Value::Null);
    for x in [Value::from(vec![Value::Null]), Value::from(map)] {
        let bytes = forge(record_of(x.clone()));
        let loaded = Snapshot::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.to_bytes(), bytes);
        assert_eq!(loaded.parallel_edge("a", "b", "k").unwrap().attrs["x"], x);
        let mut w = base.branch();
        w.add_parallel_edge("a", "b", Some("k"), 1, [("x", x.clone())])
            .unwrap();
        let change = GraphDiff {
            edge_attr_changes: vec![("a".into(), "b".into(), "j".into(), None, Some(record_of(x)))],
            ..GraphDiff::default()
        };
        w.apply_diff(&change).unwrap();
        assert_eq!(w.commit("").parallel_edge_count().unwrap(), 2);
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = u32::MAX;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// `bytes` with the multigraph flag set and a fresh checksum.
fn as_multigraph(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes[..bytes.len() - 4].to_vec();
    out[8] = 2;
    out[10] |= 8;
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

#[test]
fn encodings_and_digests() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    let empty = g.commit("");
    let bytes = empty.to_bytes();
    assert_eq!(
        &bytes[8..12],
        &[2, 0, 9, 0],
        "version 2, directed multigraph"
    );
    let simple = {
        let mut s = Graph::directed();
        s.add_nodes(["a", "b"]).unwrap();
        s.commit("")
    };
    assert_ne!(empty.content_digest(), simple.content_digest());
    g.add_parallel_edge("a", "b", Some("k"), 4, attrs(0))
        .unwrap();
    let one = g.commit("");
    // A simple graph whose edge carries a valid record becomes that multigraph when flagged.
    let mut s = Graph::directed();
    s.add_nodes(["a", "b"]).unwrap();
    s.add_edge("a", "b", 4).unwrap();
    s.set_edge_attr("a", "b", "k", record(4, 0)).unwrap();
    let forged = as_multigraph(&s.commit("").to_bytes());
    assert_eq!(forged, one.to_bytes());
    // Invariant violations are rejected.
    for (weight, attr) in [(5, record(4, 0)), (4, Value::Int(1))] {
        let mut s = Graph::directed();
        s.add_nodes(["a", "b"]).unwrap();
        s.add_edge("a", "b", weight).unwrap();
        s.set_edge_attr("a", "b", "k", attr).unwrap();
        let bad = as_multigraph(&s.commit("").to_bytes());
        assert!(matches!(
            Snapshot::from_bytes(&bad),
            Err(Error::InvalidFormat(_))
        ));
    }
    let mut s = Graph::directed();
    s.add_nodes(["a", "b"]).unwrap();
    s.add_edge("a", "b", 1).unwrap();
    s.set_node_attr("a", "n", 1).unwrap();
    let bare = as_multigraph(&s.commit("").to_bytes());
    assert!(matches!(
        Snapshot::from_bytes(&bare),
        Err(Error::InvalidFormat(_))
    ));
    // Repositories store multigraph histories like any other.
    let dir = std::env::temp_dir().join(format!("chronograph-multi-{}", std::process::id()));
    let repo = Repository::init(&dir).unwrap();
    repo.store(&one).unwrap();
    let loaded = Repository::open(&dir)
        .unwrap()
        .load(one.commit_id())
        .unwrap();
    assert!(loaded.is_multigraph());
    assert_eq!(observed(&loaded), observed(&one));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn algorithms_run_on_the_projection_and_read_parallel_edges() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["s", "m", "t"]).unwrap();
    let edge = |g: &mut Graph, u, v, w, cost: f64, times: &[i64]| {
        let times = Value::from(times.iter().map(|&t| Value::Int(t)).collect::<Vec<_>>());
        g.add_parallel_edge(
            u,
            v,
            None,
            w,
            [("cost", Value::Float(cost)), ("time", times)],
        )
        .unwrap();
    };
    edge(&mut g, "s", "m", 5, 0.5, &[1]);
    edge(&mut g, "s", "m", 2, 9.0, &[7]);
    edge(&mut g, "m", "t", 4, 1.0, &[3]);
    edge(&mut g, "m", "t", 1, 0.25, &[8]);
    let s = g.commit("");
    // Integer weights: the projection (the cheapest parallel edge) everywhere.
    assert_eq!(sssp(&s, "s").unwrap().distance_to("t").unwrap(), Some(3));
    // Real costs: the cheapest parallel cost.
    assert_eq!(
        dijkstra_path_length(&s, "s", "t", "cost").unwrap(),
        Some(0.75)
    );
    // Temporal paths: every parallel edge's contacts (s→m at 1, m→t at 3).
    let arrival =
        earliest_arrival_times(&s, "s", &Value::Int(0), None, "time", "duration").unwrap();
    assert_eq!(arrival.get("t" as &str), Some(&Value::Int(3)));
    let window = time_window(&s, &Value::Int(5), &Value::Int(10), "time", "duration").unwrap();
    assert!(window.is_multigraph());
    let kept: Vec<ParallelEdge> = window.parallel_edges().unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(window.weight("s", "m").unwrap(), 2);
}
