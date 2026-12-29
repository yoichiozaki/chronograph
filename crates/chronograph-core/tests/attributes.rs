//! Node and edge attributes: storage, versioning, diffs, merges, history and serialization,
//! checked against a plain model of nested maps.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::{
    AttrTarget, Attrs, Conflict, Error, Graph, GraphDiff, MAX_VALUE_DEPTH, Snapshot, Value, diff,
    diff_by_content, merge,
};
use common::Rng;

type AttrMap = BTreeMap<String, Value>;

/// The expected content of a version: attributes per node, weight and attributes per edge
/// (undirected keys with `u <= v`).
#[derive(Clone, Debug, PartialEq)]
struct AModel {
    directed: bool,
    nodes: BTreeMap<String, AttrMap>,
    edges: BTreeMap<(String, String), (u64, AttrMap)>,
}

impl AModel {
    fn new(directed: bool) -> Self {
        AModel {
            directed,
            nodes: BTreeMap::new(),
            edges: BTreeMap::new(),
        }
    }

    fn key(&self, u: &str, v: &str) -> (String, String) {
        if self.directed || u <= v {
            (u.into(), v.into())
        } else {
            (v.into(), u.into())
        }
    }
}

fn map_of(attrs: &Attrs) -> AttrMap {
    attrs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn content(s: &Snapshot) -> AModel {
    let mut m = AModel::new(s.is_directed());
    for (n, attrs) in s.nodes_with_attrs() {
        m.nodes.insert(n.to_string(), map_of(&attrs));
    }
    for (u, v, w, attrs) in s.edges_with_attrs() {
        m.edges
            .insert((u.to_string(), v.to_string()), (w, map_of(&attrs)));
    }
    m
}

fn random_value(rng: &mut Rng, depth: usize) -> Value {
    match rng.below(if depth < 2 { 9 } else { 7 }) {
        // Null only inside lists and maps: an attribute is never null.
        0 if depth > 0 => Value::Null,
        0 => Value::Bool(false),
        1 => Value::Bool(rng.below(2) == 1),
        2 => Value::Int(rng.below(7) as i64 - 3),
        3 => Value::Int(i64::MIN + rng.below(2) as i64),
        4 => Value::Float([0.5, -0.0, 0.0, f64::NAN, f64::INFINITY, 1e300][rng.below(6) as usize]),
        5 => Value::from(["", "x", "y", "日本"][rng.below(4) as usize]),
        6 => Value::Float(rng.below(4) as f64),
        7 => Value::from(
            (0..rng.below(3))
                .map(|_| random_value(rng, depth + 1))
                .collect::<Vec<_>>(),
        ),
        _ => {
            let mut map = Attrs::new();
            for _ in 0..rng.below(3) {
                map.insert(
                    Arc::from(["a", "b", "c"][rng.below(3) as usize]),
                    random_value(rng, depth + 1),
                );
            }
            Value::from(map)
        }
    }
}

const NAMES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
const KEYS: [&str; 4] = ["k", "label", "x", ""];

/// One random successful edit applied to both the workspace and the model.
fn random_edit(rng: &mut Rng, g: &mut Graph, m: &mut AModel) {
    loop {
        let u = *rng.pick(&NAMES);
        let v = *rng.pick(&NAMES);
        let k = *rng.pick(&KEYS);
        match rng.below(9) {
            0 if !m.nodes.contains_key(u) => {
                g.add_node(u).unwrap();
                m.nodes.insert(u.into(), AttrMap::new());
            }
            1 if m.nodes.contains_key(u) => {
                g.remove_node(u).unwrap();
                m.nodes.remove(u);
                m.edges.retain(|(a, b), _| a != u && b != u);
            }
            2 if m.nodes.contains_key(u) && m.nodes.contains_key(v) => {
                let key = m.key(u, v);
                if m.edges.contains_key(&key) {
                    continue;
                }
                let w = rng.below(5);
                g.add_edge(u, v, w).unwrap();
                m.edges.insert(key, (w, AttrMap::new()));
            }
            3 => {
                let key = m.key(u, v);
                if !m.edges.contains_key(&key) {
                    continue;
                }
                g.remove_edge(u, v).unwrap();
                m.edges.remove(&key);
            }
            4 | 5 if m.nodes.contains_key(u) => {
                let value = random_value(rng, 0);
                g.set_node_attr(u, k, value.clone()).unwrap();
                m.nodes.get_mut(u).unwrap().insert(k.into(), value);
            }
            6 if m.nodes.get(u).is_some_and(|a| a.contains_key(k)) => {
                g.remove_node_attr(u, k).unwrap();
                m.nodes.get_mut(u).unwrap().remove(k);
            }
            7 => {
                let key = m.key(u, v);
                let Some(edge) = m.edges.get_mut(&key) else {
                    continue;
                };
                let value = random_value(rng, 0);
                g.set_edge_attr(u, v, k, value.clone()).unwrap();
                edge.1.insert(k.into(), value);
            }
            8 => {
                let key = m.key(u, v);
                let Some(edge) = m.edges.get_mut(&key) else {
                    continue;
                };
                if !edge.1.contains_key(k) {
                    continue;
                }
                g.remove_edge_attr(u, v, k).unwrap();
                edge.1.remove(k);
            }
            _ => continue,
        }
        return;
    }
}

fn change(a: Option<&Value>, b: Option<&Value>) -> Option<(Option<Value>, Option<Value>)> {
    (a != b).then(|| (a.cloned(), b.cloned()))
}

/// The diff two models imply.
fn model_diff(a: &AModel, b: &AModel) -> GraphDiff {
    let s = |x: &str| -> Arc<str> { Arc::from(x) };
    let empty = AttrMap::new();
    let mut d = GraphDiff::default();
    let names: std::collections::BTreeSet<&String> = a.nodes.keys().chain(b.nodes.keys()).collect();
    for n in names {
        let (x, y) = (a.nodes.get(n), b.nodes.get(n));
        match (x, y) {
            (None, Some(_)) => d.added_nodes.push(s(n)),
            (Some(_), None) => d.removed_nodes.push(s(n)),
            _ => {}
        }
        let (x, y) = (x.unwrap_or(&empty), y.unwrap_or(&empty));
        let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
        for k in keys {
            if let Some((old, new)) = change(x.get(k), y.get(k)) {
                d.node_attr_changes.push((s(n), s(k), old, new));
            }
        }
    }
    let edges: std::collections::BTreeSet<&(String, String)> =
        a.edges.keys().chain(b.edges.keys()).collect();
    for e in edges {
        let (x, y) = (a.edges.get(e), b.edges.get(e));
        match (x, y) {
            (None, Some((w, _))) => d.added_edges.push((s(&e.0), s(&e.1), *w)),
            (Some((w, _)), None) => d.removed_edges.push((s(&e.0), s(&e.1), *w)),
            (Some((w1, _)), Some((w2, _))) if w1 != w2 => {
                d.weight_changes.push((s(&e.0), s(&e.1), *w1, *w2));
            }
            _ => {}
        }
        let (x, y) = (x.map_or(&empty, |e| &e.1), y.map_or(&empty, |e| &e.1));
        let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
        for k in keys {
            if let Some((old, new)) = change(x.get(k), y.get(k)) {
                d.edge_attr_changes.push((s(&e.0), s(&e.1), s(k), old, new));
            }
        }
    }
    d
}

#[test]
fn random_histories_match_the_model() {
    let mut rng = Rng::new(2026);
    for round in 0..60 {
        let directed = round % 2 == 0;
        let mut g = Graph::new(directed);
        let mut m = AModel::new(directed);
        let mut versions: Vec<(Snapshot, AModel)> = Vec::new();
        for step in 0..30 {
            for _ in 0..rng.below(5) {
                random_edit(&mut rng, &mut g, &mut m);
            }
            let snap = g.commit(&format!("v{step}"));
            assert_eq!(content(&snap), m, "round {round} step {step}");
            versions.push((snap.clone(), m.clone()));
            // Branch from a random earlier version now and then (siblings and cousins).
            if rng.below(4) == 0 {
                let (base, model) = versions[rng.below(versions.len() as u64) as usize].clone();
                g = base.branch();
                m = model;
            }
        }
        for _ in 0..25 {
            let (a, ma) = &versions[rng.below(versions.len() as u64) as usize];
            let (b, mb) = &versions[rng.below(versions.len() as u64) as usize];
            let expected = model_diff(ma, mb);
            let d = diff(a, b).unwrap();
            assert_eq!(d, expected, "diff (round {round})");
            assert_eq!(diff_by_content(a, b).unwrap(), expected, "diff_by_content");
            assert_eq!(d.inverse(), diff(b, a).unwrap(), "inverse");
            // Applying the diff to the old version reproduces the new content.
            let mut w = a.branch();
            w.apply_diff(&d).unwrap();
            assert_eq!(content(&w.commit("applied")), *mb, "apply_diff");
            // Composition through a third version.
            let (c, mc) = &versions[rng.below(versions.len() as u64) as usize];
            let composed = d.then(&diff(b, c).unwrap(), directed).unwrap();
            assert_eq!(composed, model_diff(ma, mc), "then");
            // Serialization round trip with a stable encoding and digest.
            let bytes = a.to_bytes();
            let back = Snapshot::from_bytes(&bytes).unwrap();
            assert_eq!(content(&back), *ma, "round trip");
            assert_eq!(back.to_bytes(), bytes, "canonical bytes");
            assert_eq!(back.content_digest(), a.content_digest(), "digest");
            assert_eq!(bytes[8], if a.has_attributes() { 2 } else { 1 });
        }
    }
}

/// What a batch of assignments to nodes (`v` is `None`) or edges must do to `m`: the first item
/// in input order that cannot be applied fails the batch, and then nothing changes.
fn assign(m: &mut AModel, items: &[(&str, Option<&str>, &str, Value)]) -> Result<(), Error> {
    let mut after = m.clone();
    let mut seen = std::collections::BTreeSet::new();
    for (u, v, k, value) in items {
        let (attrs, target, id) = match v {
            None => (
                after.nodes.get_mut(*u),
                AttrTarget::Node(u.to_string()),
                (u.to_string(), String::new()),
            ),
            Some(v) => {
                if let Some(missing) = [*u, *v].iter().find(|n| !m.nodes.contains_key(**n)) {
                    return Err(Error::NodeNotFound(missing.to_string()));
                }
                let key = m.key(u, v);
                let edge = after.edges.get_mut(&key).map(|e| &mut e.1);
                (edge, AttrTarget::Edge(u.to_string(), v.to_string()), key)
            }
        };
        let Some(attrs) = attrs else {
            return Err(match v {
                None => Error::NodeNotFound(u.to_string()),
                Some(v) => Error::EdgeNotFound(u.to_string(), v.to_string()),
            });
        };
        if *value == Value::Null {
            return Err(Error::InvalidArgument(String::new()));
        }
        if !seen.insert((id, *k)) {
            let key = k.to_string();
            return Err(Error::DuplicateAttribute { target, key });
        }
        attrs.insert(k.to_string(), value.clone());
    }
    *m = after;
    Ok(())
}

#[test]
fn random_batches_match_the_model() {
    let mut rng = Rng::new(444);
    let many: Vec<String> = (0..60).map(|i| format!("n{i}")).collect();
    let keys: Vec<String> = (0..40).map(|i| format!("k{i}")).collect();
    let (mut applied, mut large, mut refused) = (0, 0, [0; 4]);
    for round in 0..96 {
        let directed = round % 2 == 0;
        // Few names make repetitions likely; the many of every eighth round give long batches.
        let names: Vec<&str> = match round % 8 {
            0 | 1 => many.iter().map(String::as_str).collect(),
            _ => NAMES.to_vec(),
        };
        let mut g = Graph::new(directed);
        let mut m = AModel::new(directed);
        for n in &names[1..] {
            g.add_node(n).unwrap();
            m.nodes.insert(n.to_string(), AttrMap::new());
        }
        for u in &names[1..] {
            for v in &names[1..] {
                let key = m.key(u, v);
                if rng.below(10) < 7 && !m.edges.contains_key(&key) {
                    g.add_edge(u, v, 1).unwrap();
                    m.edges.insert(key, (1, AttrMap::new()));
                }
            }
        }
        for _ in 0..4 {
            let before = g.commit("before");
            let nodes = rng.below(3) == 0;
            // Every pair once, in random order, and then perhaps something that is wrong.
            let targets: Vec<(&str, Option<&str>)> = if nodes {
                m.nodes.keys().map(|n| (n.as_str(), None)).collect()
            } else {
                m.edges
                    .keys()
                    .map(|(u, v)| {
                        let turned = !directed && rng.below(2) == 0;
                        let (u, v) = if turned { (v, u) } else { (u, v) };
                        (u.as_str(), Some(v.as_str()))
                    })
                    .collect()
            };
            let mut items: Vec<(&str, Option<&str>, &str, Value)> = Vec::new();
            for &(u, v) in &targets {
                for k in &keys[..rng.below(if nodes { 40 } else { 6 }) as usize] {
                    items.push((u, v, k, random_value(&mut rng, 0)));
                }
            }
            if rng.below(2) == 0 {
                rng.shuffle(&mut items);
            }
            for _ in 0..rng.below(3) {
                let at = rng.below(items.len() as u64 + 1) as usize;
                let (u, v) = (*rng.pick(&names), *rng.pick(&names));
                let value = match rng.below(3) {
                    0 => Value::Null,
                    _ => Value::Int(7),
                };
                let k = rng.pick(&keys[..4]);
                items.insert(at, (u, (!nodes).then_some(v), k, value));
            }
            let mut after = m.clone();
            let expected = assign(&mut after, &items);
            let found = if nodes {
                g.set_node_attrs(items.iter().map(|(u, _, k, x)| (*u, *k, x.clone())))
            } else {
                let edges = items.iter();
                g.set_edge_attrs(edges.map(|(u, v, k, x)| (*u, v.unwrap(), *k, x.clone())))
            };
            match (&found, &expected) {
                (Err(Error::InvalidArgument(_)), Err(Error::InvalidArgument(_))) => refused[0] += 1,
                _ => assert_eq!(found, expected, "round {round}"),
            }
            match expected {
                Ok(()) => {
                    applied += 1;
                    large += usize::from(items.len() > 4096);
                }
                Err(Error::DuplicateAttribute { .. }) => refused[1] += 1,
                Err(Error::NodeNotFound(_)) => refused[2] += 1,
                Err(Error::EdgeNotFound(..)) => refused[3] += 1,
                Err(_) => {}
            }
            let snap = g.commit("after");
            assert_eq!(content(&snap), after, "round {round}");
            assert_eq!(diff(&before, &snap).unwrap(), model_diff(&m, &after));
            m = after;
        }
    }
    assert!(applied > 50 && large > 5, "{applied} {large}");
    assert!(refused.iter().all(|&n| n > 10), "{refused:?}");
}

#[test]
fn attribute_edits_validate_and_are_atomic() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.set_node_attr("a", "k", 1).unwrap();
    let before = g.commit("v1");
    let mut w = before.branch();
    // Unknown node, unknown edge, missing attribute, duplicates, depth.
    assert_eq!(
        w.set_node_attr("z", "k", 1),
        Err(Error::NodeNotFound("z".into()))
    );
    assert_eq!(
        w.set_edge_attr("a", "a", "k", 1),
        Err(Error::EdgeNotFound("a".into(), "a".into()))
    );
    let missing = w.remove_node_attr("b", "k");
    assert_eq!(
        missing,
        Err(Error::AttributeNotFound {
            target: AttrTarget::Node("b".into()),
            key: "k".into()
        })
    );
    assert_eq!(
        missing.unwrap_err().to_string(),
        r#"node "b" has no attribute "k""#
    );
    let mut deep = Value::Null;
    for _ in 0..=MAX_VALUE_DEPTH {
        deep = Value::from(vec![deep]);
    }
    assert!(matches!(
        w.set_node_attr("a", "deep", deep),
        Err(Error::InvalidArgument(_))
    ));
    // A failing batch changes nothing, even when its first items are valid.
    let batch = vec![
        ("a", "k", Value::Int(2)),
        ("b", "new", Value::Int(3)),
        ("a", "k", Value::Int(4)),
    ];
    assert!(matches!(
        w.set_node_attrs(batch),
        Err(Error::DuplicateAttribute { .. })
    ));
    // Both orientations name the same undirected edge; the error names it as given.
    let duplicate = w.set_edge_attrs(vec![
        ("a", "b", "k", Value::Int(1)),
        ("b", "a", "k", Value::Int(2)),
    ]);
    assert_eq!(
        duplicate,
        Err(Error::DuplicateAttribute {
            target: AttrTarget::Edge("b".into(), "a".into()),
            key: "k".into()
        })
    );
    assert_eq!(
        duplicate.unwrap_err().to_string(),
        r#"attribute "k" of edge ("b", "a") appears more than once in the batch"#
    );
    assert!(!w.has_uncommitted_edits());
    assert!(diff(&before, &w.commit("unchanged")).unwrap().is_empty());
}

/// Something that is another text whenever it is asked.
struct Text(std::cell::Cell<usize>, [&'static str; 2]);

impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self.1[self.0.replace(1)]
    }
}

#[test]
fn a_batch_asks_every_name_once_also_for_an_error() {
    let text = |first, then| Text(std::cell::Cell::new(0), [first, then]);
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let items = [1, 2].map(|x| (text("a", "c"), text("k", "other"), Value::Int(x)));
    assert_eq!(
        g.set_node_attrs(items),
        Err(Error::DuplicateAttribute {
            target: AttrTarget::Node("a".into()),
            key: "k".into()
        })
    );
    let ends = [("a", "b"), ("b", "a")];
    let items = ends.map(|(u, v)| {
        (
            text(u, "c"),
            text(v, "c"),
            text("k", "other"),
            Value::Int(1),
        )
    });
    assert_eq!(
        g.set_edge_attrs(items),
        Err(Error::DuplicateAttribute {
            target: AttrTarget::Edge("b".into(), "a".into()),
            key: "k".into()
        })
    );
}

#[test]
fn a_batch_of_removals_fails_at_the_first_wrong_one_as_it_was_given() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    for k in ["k", "l", "m"] {
        g.set_node_attrs([("a", k, 1.into()), ("b", k, 2.into())])
            .unwrap();
        g.set_edge_attrs([("a", "b", k, 1.into()), ("b", "c", k, 2.into())])
            .unwrap();
    }
    let base = g.commit("base");
    let mut w = base.branch();
    let node = |id: &str| AttrTarget::Node(id.into());
    let edge = |u: &str, v: &str| AttrTarget::Edge(u.into(), v.into());
    let unset = |target, key: &str| Error::AttributeNotFound {
        target,
        key: key.into(),
    };
    let twice = |target, key: &str| Error::DuplicateAttribute {
        target,
        key: key.into(),
    };
    for (items, error) in [
        ([("a", "k"), ("a", "k"), ("c", "k")], twice(node("a"), "k")),
        ([("a", "k"), ("c", "k"), ("a", "k")], unset(node("c"), "k")),
        ([("a", "x"), ("a", "x"), ("z", "k")], unset(node("a"), "x")),
        (
            [("z", "k"), ("a", "k"), ("a", "k")],
            Error::NodeNotFound("z".into()),
        ),
    ] {
        assert_eq!(w.remove_node_attrs(items), Err(error));
    }
    let (ab, ba) = (("a", "b", "k"), ("b", "a", "k"));
    for (items, error) in [
        ([ab, ba, ("a", "c", "k")], twice(edge("b", "a"), "k")),
        ([ba, ab, ("a", "z", "k")], twice(edge("a", "b"), "k")),
        ([ab, ("c", "b", "x"), ba], unset(edge("c", "b"), "x")),
        (
            [("c", "a", "k"), ab, ba],
            Error::EdgeNotFound("c".into(), "a".into()),
        ),
        ([("a", "z", "k"), ab, ba], Error::NodeNotFound("z".into())),
    ] {
        assert_eq!(w.remove_edge_attrs(items), Err(error));
    }
    assert!(!w.has_uncommitted_edits());

    w.remove_node_attrs([("b", "m"), ("a", "k"), ("b", "k")])
        .unwrap();
    w.remove_edge_attrs([("c", "b", "l"), ("b", "a", "m"), ("b", "c", "k")])
        .unwrap();
    let after = w.commit("after");
    let mut model = content(&base);
    for (id, k) in [("a", "k"), ("b", "k"), ("b", "m")] {
        model.nodes.get_mut(id).unwrap().remove(k).unwrap();
    }
    for (u, v, k) in [("a", "b", "m"), ("b", "c", "k"), ("b", "c", "l")] {
        let edge = model.edges.get_mut(&(u.into(), v.into())).unwrap();
        edge.1.remove(k).unwrap();
    }
    assert_eq!(content(&after), model);
    assert_eq!(
        diff(&base, &after).unwrap(),
        model_diff(&content(&base), &model)
    );
}

#[test]
fn removal_drops_attributes_and_readding_does_not_restore_them() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])
        .unwrap();
    g.set_node_attr("b", "role", "hub").unwrap();
    g.set_edge_attr("a", "b", "cap", 3).unwrap();
    g.set_edge_attr("b", "c", "cap", 4).unwrap();
    g.set_edge_attr("c", "a", "cap", 5).unwrap();
    let v1 = g.commit("v1");
    g.remove_node("b").unwrap();
    g.add_node("b").unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let v2 = g.commit("v2");
    assert!(v2.node_attrs("b").unwrap().is_empty());
    assert!(v2.edge_attrs("a", "b").unwrap().is_empty());
    assert_eq!(v2.edge_attr("c", "a", "cap").unwrap(), Some(Value::Int(5)));
    let d = diff(&v1, &v2).unwrap();
    assert_eq!(
        d.node_attr_changes,
        vec![("b".into(), "role".into(), Some(Value::from("hub")), None)]
    );
    assert_eq!(
        d.edge_attr_changes,
        vec![
            (
                "a".into(),
                "b".into(),
                "cap".into(),
                Some(Value::Int(3)),
                None
            ),
            (
                "b".into(),
                "c".into(),
                "cap".into(),
                Some(Value::Int(4)),
                None
            ),
        ]
    );
    // The old version keeps everything.
    assert_eq!(v1.node_attr("b", "role").unwrap(), Some(Value::from("hub")));
}

#[test]
fn unchanged_attribute_maps_are_shared_between_versions() {
    let mut g = Graph::undirected();
    let ids: Vec<String> = (0..200).map(|i| format!("n{i}")).collect();
    g.add_nodes(&ids).unwrap();
    for id in &ids {
        g.set_node_attr(id, "pop", 1).unwrap();
    }
    let v1 = g.commit("v1");
    g.set_node_attr("n7", "pop", 2).unwrap();
    let v2 = g.commit("v2");
    for id in &ids {
        let (a, b) = (v1.node_attrs(id).unwrap(), v2.node_attrs(id).unwrap());
        assert_eq!(Arc::ptr_eq(&a, &b), id != "n7", "{id}");
    }
}

#[test]
fn same_value_writes_keep_the_stored_maps() {
    let nan = Value::Float(f64::from_bits(0x7ff8_0000_0000_1234));
    let nested = || Value::from(vec![Value::from("a"), Value::Float(f64::NAN)]);
    let mut g = Graph::undirected();
    g.add_nodes(["x", "y", "z"]).unwrap();
    g.add_edges([("x", "y", 1), ("y", "z", 1)]).unwrap();
    g.set_node_attrs([
        ("x", "f", nan.clone()),
        ("y", "f", nested()),
        ("z", "f", Value::Float(-0.0)),
    ])
    .unwrap();
    g.set_edge_attrs([("x", "y", "f", nan.clone()), ("y", "z", "f", nested())])
        .unwrap();
    let base = g.commit("base");
    let mut w = base.branch();
    // A bit-identical NaN and an equal (separately built) nested value are no change; -0.0 to
    // 0.0 is one.
    w.set_node_attrs([
        ("x", "f", nan.clone()),
        ("y", "f", nested()),
        ("z", "f", Value::Float(0.0)),
    ])
    .unwrap();
    w.set_edge_attrs([("y", "x", "f", nan), ("z", "y", "f", nested())])
        .unwrap();
    assert!(w.has_uncommitted_edits());
    let next = w.commit("rewritten");
    let shared = |a: Arc<Attrs>, b: Arc<Attrs>| Arc::ptr_eq(&a, &b);
    let node = |s: &Snapshot, n: &str| s.node_attrs(n).unwrap();
    let edge = |s: &Snapshot, u: &str, v: &str| s.edge_attrs(u, v).unwrap();
    assert!(shared(node(&base, "x"), node(&next, "x")));
    assert!(shared(node(&base, "y"), node(&next, "y")));
    assert!(!shared(node(&base, "z"), node(&next, "z")));
    assert!(shared(edge(&base, "x", "y"), edge(&next, "x", "y")));
    assert!(shared(edge(&base, "y", "z"), edge(&next, "y", "z")));
    let d = diff(&base, &next).unwrap();
    let flip = (
        "z".into(),
        "f".into(),
        Some(Value::Float(-0.0)),
        Some(Value::Float(0.0)),
    );
    assert_eq!((d.len(), d.node_attr_changes), (1, vec![flip]));
}

#[test]
fn a_comparison_by_content_goes_by_type_and_bits_and_knows_a_nested_null() {
    let null = || Value::from(vec![Value::Null]);
    let pairs = [
        ("bits", Some(Value::Float(-0.0)), Some(Value::Float(0.0))),
        ("gone", Some(null()), None),
        ("new", None, Some(null())),
        ("type", Some(Value::Int(1)), Some(Value::Float(1.0))),
        (
            "same",
            Some(Value::Float(f64::NAN)),
            Some(Value::Float(f64::NAN)),
        ),
        ("same null", Some(null()), Some(null())),
    ];
    type Pair = (&'static str, Option<Value>, Option<Value>);
    let graph = |side: fn(&Pair) -> Option<Value>| {
        let mut g = Graph::directed();
        g.add_nodes(["x", "y"]).unwrap();
        g.add_edge("x", "y", 1).unwrap();
        for pair in &pairs {
            if let Some(value) = side(pair) {
                g.set_node_attrs([("y", pair.0, value.clone())]).unwrap();
                g.set_edge_attrs([("x", "y", pair.0, value)]).unwrap();
            }
        }
        g.commit("one")
    };
    let d = diff_by_content(&graph(|p| p.1.clone()), &graph(|p| p.2.clone())).unwrap();
    let changed = || pairs[..4].iter().cloned();
    let nodes: Vec<_> = changed()
        .map(|(k, x, y)| ("y".into(), k.into(), x, y))
        .collect();
    let edges: Vec<_> = changed()
        .map(|(k, x, y)| ("x".into(), "y".into(), k.into(), x, y))
        .collect();
    assert_eq!((d.len(), d.node_attr_changes), (8, nodes));
    assert_eq!(d.edge_attr_changes, edges);
}

#[test]
fn apply_diff_and_merge_follow_the_three_way_rule_for_attributes() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    g.set_node_attr("a", "color", "red").unwrap();
    g.set_edge_attr("a", "b", "cap", 10).unwrap();
    let base = g.commit("base");

    // Different keys on each side merge; the same key set identically merges too.
    let mut left = base.branch();
    left.set_node_attr("a", "size", 3).unwrap();
    left.set_edge_attr("b", "a", "cap", 20).unwrap();
    let left = left.commit("left");
    let mut right = base.branch();
    right.set_node_attr("a", "shape", "box").unwrap();
    right.set_node_attr("c", "size", 1).unwrap();
    let right = right.commit("right");
    let merged = merge(&left, &right, "merge").unwrap();
    assert_eq!(
        map_of(&merged.node_attrs("a").unwrap()),
        [
            ("color".into(), Value::from("red")),
            ("shape".into(), Value::from("box")),
            ("size".into(), Value::Int(3)),
        ]
        .into_iter()
        .collect::<AttrMap>()
    );
    assert_eq!(
        merged.edge_attr("a", "b", "cap").unwrap(),
        Some(Value::Int(20))
    );
    assert_eq!(merged.node_attr("c", "size").unwrap(), Some(Value::Int(1)));

    // The same key changed differently: one Attribute conflict, nothing applied.
    let mut other = base.branch();
    other.set_edge_attr("a", "b", "cap", 30).unwrap();
    let other = other.commit("other");
    match merge(&left, &other, "m") {
        Err(Error::MergeConflict(c)) => assert_eq!(
            c,
            vec![Conflict::Attribute {
                u: "a".into(),
                v: Some("b".into()),
                key: "cap".into(),
                base: Some(Value::Int(10)),
                ours: Some(Value::Int(20)),
                theirs: Some(Value::Int(30)),
            }]
        ),
        r => panic!("expected a conflict, got {r:?}"),
    }

    // Edit on one side, delete on the other: AttributesInUse (node and edge).
    let mut deleter = base.branch();
    deleter.remove_node("a").unwrap();
    let deleter = deleter.commit("delete a");
    match merge(&left, &deleter, "m") {
        Err(Error::MergeConflict(c)) => {
            assert!(c.contains(&Conflict::AttributesInUse {
                u: "a".into(),
                v: None,
                keys: vec!["size".into()],
            }));
            assert!(
                c.iter()
                    .any(|x| matches!(x, Conflict::Attribute { key, .. } if key == "cap"))
            );
        }
        r => panic!("expected conflicts, got {r:?}"),
    }

    // Setting an attribute on an element the change set does not leave in place.
    let mut w = base.branch();
    w.remove_edge("b", "c").unwrap();
    let patch = GraphDiff {
        edge_attr_changes: vec![(
            "b".into(),
            "c".into(),
            "k".into(),
            None,
            Some(Value::Int(1)),
        )],
        ..GraphDiff::default()
    };
    match w.apply_diff(&patch) {
        Err(Error::MergeConflict(c)) => assert_eq!(
            c,
            vec![Conflict::MissingAttributeTarget {
                u: "b".into(),
                v: Some("c".into()),
                key: "k".into(),
            }]
        ),
        r => panic!("expected a conflict, got {r:?}"),
    }
    // A change set naming an attribute twice is malformed.
    let twice = GraphDiff {
        node_attr_changes: vec![
            ("a".into(), "k".into(), None, Some(Value::Int(1))),
            ("a".into(), "k".into(), None, Some(Value::Int(2))),
        ],
        ..GraphDiff::default()
    };
    assert!(matches!(
        w.apply_diff(&twice),
        Err(Error::DuplicateAttribute { .. })
    ));
    // Applying the same change set twice is a no-op the second time.
    let d = diff(&base, &left).unwrap();
    let mut again = base.branch();
    again.apply_diff(&d).unwrap();
    again.apply_diff(&d).unwrap();
    assert_eq!(content(&again.commit("again")), content(&left));
}

#[test]
fn attribute_history_lists_every_change() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.set_edge_attr("a", "b", "state", "open").unwrap();
    let v1 = g.commit("v1");
    g.set_edge_attr("b", "a", "state", "closed").unwrap();
    let v2 = g.commit("v2");
    g.remove_edge("a", "b").unwrap();
    let v3 = g.commit("v3");
    let history = v3.edge_attr_history("b", "a", "state");
    assert_eq!(
        history,
        vec![
            (v1.version_id(), None, Some(Value::from("open"))),
            (
                v2.version_id(),
                Some(Value::from("open")),
                Some(Value::from("closed"))
            ),
            (v3.version_id(), Some(Value::from("closed")), None),
        ]
    );
    assert!(v3.node_attr_history("a", "missing").is_empty());
}

#[test]
fn format_version_2_is_canonical_and_validated() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 3).unwrap();
    g.set_node_attr("a", "n", -2).unwrap();
    g.set_edge_attr("a", "b", "f", 1.5).unwrap();
    let snap = g.commit("m");
    let bytes = snap.to_bytes();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    // magic, version 2, directed with attributes, message "m", nodes a b, edge (0, 1, 3), node attrs
    // [(0, {"n": int -2})], edge attrs [(0, {"f": float 1.5})], CRC-32.
    let expected_body = "434852475241504802000500016d0201610162010001030100010\
                         16e0303010001016604000000000000f83f";
    assert!(hex.starts_with(expected_body), "{hex}");
    assert_eq!(bytes.len(), expected_body.len() / 2 + 4);
    // Equal content from another history encodes identically.
    let mut h = Graph::directed();
    h.add_nodes(["b", "a"]).unwrap();
    h.add_edge("a", "b", 3).unwrap();
    h.set_edge_attr("a", "b", "f", 1.5).unwrap();
    h.set_node_attr("a", "n", 7).unwrap();
    h.set_node_attr("a", "n", -2).unwrap();
    assert_eq!(h.commit("m").to_bytes(), bytes);
    // A version-2 header without attributes, or with an unknown tag, is rejected.
    let mut plain = Graph::directed();
    plain.add_node("a").unwrap();
    let mut v2 = plain.commit("").to_bytes();
    v2[8] = 2;
    let body_end = v2.len() - 4;
    v2.truncate(body_end);
    v2.extend_from_slice(&[0, 0]);
    let crc = crc32(&v2);
    v2.extend_from_slice(&crc.to_le_bytes());
    assert!(matches!(
        Snapshot::from_bytes(&v2),
        Err(Error::InvalidFormat(m)) if m.contains("version 1")
    ));
    let mut bad = bytes.clone();
    let tag = bytes.len() - 4 - 9; // the float tag of the last value
    bad[tag] = 9;
    let body_end = bad.len() - 4;
    bad.truncate(body_end);
    let crc = crc32(&bad);
    bad.extend_from_slice(&crc.to_le_bytes());
    assert!(matches!(
        Snapshot::from_bytes(&bad),
        Err(Error::InvalidFormat(m)) if m.contains("tag")
    ));
}

/// Frames a version-2 body (directed with attributes, empty message, nodes "a" and "b", edge a → b of weight 1)
/// followed by `sections`, with a valid checksum.
fn v2_with_sections(sections: &[u8]) -> Vec<u8> {
    let mut out = b"CHRGRAPH".to_vec();
    out.extend_from_slice(&[2, 0, 5, 0, 0, 2, 1, b'a', 1, b'b', 1, 0, 1, 1]);
    out.extend_from_slice(sections);
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

#[test]
fn version_2_rejects_every_malformed_attribute_section() {
    // node 0 = {"k": 1}, no edge attributes
    let valid = v2_with_sections(&[1, 0, 1, 1, b'k', 3, 2, 0]);
    let snap = Snapshot::from_bytes(&valid).unwrap();
    assert_eq!(snap.node_attr("a", "k").unwrap(), Some(Value::Int(1)));
    assert_eq!(snap.to_bytes(), valid);
    let nested = |levels: usize| {
        let mut s = vec![1, 0, 1, 1, b'k'];
        for _ in 0..levels {
            s.extend_from_slice(&[6, 1]);
        }
        s.extend_from_slice(&[3, 2, 0]);
        s
    };
    let deepest = Snapshot::from_bytes(&v2_with_sections(&nested(MAX_VALUE_DEPTH))).unwrap();
    assert!(deepest.has_attributes());
    let null_in_list = Snapshot::from_bytes(&v2_with_sections(&[1, 0, 1, 1, b'k', 6, 1, 0, 0]));
    assert_eq!(
        null_in_list.unwrap().node_attr("a", "k").unwrap(),
        Some(Value::from(vec![Value::Null]))
    );
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("node index out of range", vec![1, 2, 1, 1, b'k', 3, 2, 0]),
        (
            "node indexes not increasing",
            vec![2, 1, 1, 1, b'k', 3, 2, 0, 1, 1, b'k', 3, 2, 0],
        ),
        (
            "repeated node index",
            vec![2, 0, 1, 1, b'k', 3, 2, 0, 1, 1, b'j', 3, 2, 0],
        ),
        ("edge index out of range", vec![0, 1, 1, 1, 1, b'k', 3, 2]),
        ("empty attribute list", vec![1, 0, 0, 0]),
        (
            "unordered keys",
            vec![1, 0, 2, 1, b'b', 3, 2, 1, b'a', 3, 2, 0],
        ),
        (
            "repeated key",
            vec![1, 0, 2, 1, b'a', 3, 2, 1, b'a', 3, 4, 0],
        ),
        (
            "unordered keys inside a map value",
            vec![1, 0, 1, 1, b'k', 7, 2, 1, b'b', 3, 2, 1, b'a', 3, 2, 0],
        ),
        ("null attribute", vec![1, 0, 1, 1, b'k', 0, 0]),
        // What a value may be, the attributes of an element may not, also if it came first.
        (
            "empty attribute list after an empty map value",
            vec![2, 0, 1, 1, b'k', 7, 0, 1, 0, 0],
        ),
        (
            "null attribute after the same map as a value",
            vec![2, 0, 1, 1, b'k', 7, 1, 1, b'j', 0, 1, 1, 1, b'j', 0, 0],
        ),
        ("unknown tag", vec![1, 0, 1, 1, b'k', 8, 0]),
        ("invalid UTF-8 key", vec![1, 0, 1, 1, 0xff, 3, 2, 0]),
        (
            "invalid UTF-8 string",
            vec![1, 0, 1, 1, b'k', 5, 1, 0xff, 0],
        ),
        (
            "non-minimal varint",
            vec![1, 0, 1, 1, b'k', 3, 0x82, 0x00, 0],
        ),
        ("truncated float", vec![1, 0, 1, 1, b'k', 4, 0, 0, 0]),
        ("count beyond the input", vec![100, 0, 1, 1, b'k', 3, 2, 0]),
        (
            "list count beyond the input",
            vec![1, 0, 1, 1, b'k', 6, 100, 0],
        ),
        ("no attributes at all", vec![0, 0]),
        ("trailing bytes", vec![1, 0, 1, 1, b'k', 3, 2, 0, 0]),
        ("missing edge section", vec![1, 0, 1, 1, b'k', 3, 2]),
        ("too deep", nested(MAX_VALUE_DEPTH + 1)),
    ];
    for (what, sections) in cases {
        assert!(
            matches!(
                Snapshot::from_bytes(&v2_with_sections(&sections)),
                Err(Error::InvalidFormat(_))
            ),
            "{what} was accepted"
        );
    }
}

#[test]
fn digests_ignore_history_and_include_attributes() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let plain = g.commit("plain");
    g.set_node_attr("a", "k", 1).unwrap();
    let with = g.commit("with");
    assert_ne!(plain.content_digest(), with.content_digest());
    g.remove_node_attr("a", "k").unwrap();
    let back = g.commit("back");
    assert_eq!(plain.content_digest(), back.content_digest());
    // Int and float are different values.
    let mut x = plain.branch();
    x.set_node_attr("a", "k", 1.0).unwrap();
    assert_ne!(x.commit("float").content_digest(), with.content_digest());
}

/// CRC-32 (IEEE), as in the format.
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
