//! Graph operators of the algorithm library: exact block weights, attribute preservation.

use std::collections::HashMap;
use std::sync::Arc;

use chronograph_core::algorithms::{
    compose, disjoint_union, edge_subgraph, ego_graph, quotient_graph, relabel_nodes, reverse,
    subgraph, to_directed, union,
};
use chronograph_core::{Error, ErrorKind, Graph, Snapshot, Value};

fn graph(directed: bool, edges: &[(&str, &str, u64)]) -> Snapshot {
    let mut g = Graph::new(directed);
    for &(u, v, w) in edges {
        for id in [u, v] {
            if !g.has_node(id) {
                g.add_node(id).unwrap();
            }
        }
        g.add_edge(u, v, w).unwrap();
    }
    g.commit("input")
}

fn edge_list(s: &Snapshot) -> Vec<(String, String, u64)> {
    s.edges()
        .into_iter()
        .map(|(u, v, w): (Arc<str>, Arc<str>, u64)| (u.to_string(), v.to_string(), w))
        .collect()
}

#[test]
fn quotient_graph_sums_block_weights_exactly_or_reports_overflow() {
    let blocks = [vec!["a", "b"], vec!["c"]];
    for directed in [false, true] {
        let exact = graph(directed, &[("a", "c", u64::MAX - 1), ("b", "c", 1)]);
        let q = quotient_graph(&exact, &blocks, true).unwrap();
        assert_eq!(edge_list(&q), [("a".into(), "c".into(), u64::MAX)]);
        let q = quotient_graph(&exact, &blocks, false).unwrap();
        assert_eq!(edge_list(&q), [("a".into(), "c".into(), 2)]);

        let wrapping = graph(directed, &[("a", "c", u64::MAX), ("b", "c", 1)]);
        let err = quotient_graph(&wrapping, &blocks, true).unwrap_err();
        assert_eq!(err, Error::Overflow("quotient edge weight"));
        assert_eq!(err.kind(), ErrorKind::Overflow);
        let q = quotient_graph(&wrapping, &blocks, false).unwrap();
        assert_eq!(edge_list(&q), [("a".into(), "c".into(), 2)]);
    }
    // Opposite arcs of a directed graph stay separate block arcs.
    let opposite = graph(true, &[("a", "c", u64::MAX), ("c", "b", u64::MAX)]);
    let q = quotient_graph(&opposite, &blocks, true).unwrap();
    assert_eq!(
        edge_list(&q),
        [
            ("a".into(), "c".into(), u64::MAX),
            ("c".into(), "a".into(), u64::MAX)
        ]
    );
}

/// Every node and edge with its attributes, in ID order.
type Content = (Vec<(String, String)>, Vec<(String, String, u64, String)>);

fn content(s: &Snapshot) -> Content {
    let nodes = s
        .nodes_with_attrs()
        .into_iter()
        .map(|(v, a)| (v.to_string(), format!("{a:?}")))
        .collect();
    let edges = s
        .edges_with_attrs()
        .into_iter()
        .map(|(u, v, w, a)| (u.to_string(), v.to_string(), w, format!("{a:?}")))
        .collect();
    (nodes, edges)
}

fn attributed(directed: bool) -> Snapshot {
    let mut g = Graph::new(directed);
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "a", 3), ("c", "c", 4)])
        .unwrap();
    g.set_node_attr("a", "type", "start").unwrap();
    g.set_node_attr("d", "level", 7).unwrap();
    g.set_edge_attr("a", "b", "time", 5).unwrap();
    g.set_edge_attr("a", "b", "cost", 0.25).unwrap();
    g.set_edge_attr("c", "a", "time", vec![Value::from(1), Value::from(9)])
        .unwrap();
    g.set_edge_attr("c", "c", "cost", -1.5).unwrap();
    g.commit("attributed")
}

#[test]
fn operators_that_keep_nodes_and_edges_keep_their_attributes() {
    for directed in [false, true] {
        let s = attributed(directed);
        let all = s.nodes();
        let all: Vec<&str> = all.iter().map(|v| &**v).collect();
        let same = |t: &Snapshot| {
            assert_eq!(content(t), content(&s));
            assert!(!t.same_lineage(&s));
        };
        same(&subgraph(&s, &all).unwrap());
        same(&relabel_nodes(&s, &HashMap::new()).unwrap());
        same(&compose(&s, &s).unwrap());
        same(&union(&s, &graph(directed, &[])).unwrap());
        let picked: Vec<(&str, &str)> = [("a", "b"), ("c", "a"), ("c", "c")].into();
        let t = edge_subgraph(&s, &picked).unwrap();
        let want: Vec<_> = content(&s)
            .1
            .into_iter()
            .filter(|(u, v, _, _)| !matches!((u.as_str(), v.as_str()), ("b", "c") | ("c", "b")))
            .collect();
        assert_eq!(content(&t).1, want);
        assert_eq!(content(&t).0, content(&s).0[..3].to_vec());
        let t = ego_graph(&s, "a", 1, true, false, false).unwrap();
        assert_eq!(
            t.node_attr("a", "type").unwrap(),
            Some(Value::from("start"))
        );
        assert_eq!(t.edge_attr("a", "b", "time").unwrap(), Some(Value::from(5)));
        let mapping: HashMap<String, String> = [("a".into(), "z".into())].into();
        let t = relabel_nodes(&s, &mapping).unwrap();
        assert_eq!(
            t.node_attr("z", "type").unwrap(),
            Some(Value::from("start"))
        );
        assert_eq!(
            t.edge_attr("z", "b", "cost").unwrap(),
            Some(Value::from(0.25))
        );
        assert_eq!(
            t.edge_attr("c", "z", "time").unwrap(),
            s.edge_attr("c", "a", "time").unwrap()
        );
        let t = disjoint_union(&s, &s).unwrap();
        for prefix in ["0-", "1-"] {
            let (a, b, c) = (
                format!("{prefix}a"),
                format!("{prefix}b"),
                format!("{prefix}c"),
            );
            assert_eq!(t.node_attr(&a, "type").unwrap(), Some(Value::from("start")));
            assert_eq!(t.edge_attr(&a, &b, "time").unwrap(), Some(Value::from(5)));
            assert_eq!(
                t.edge_attr(&c, &c, "cost").unwrap(),
                Some(Value::from(-1.5))
            );
        }
        if directed {
            let t = reverse(&s).unwrap();
            assert_eq!(
                t.edge_attr("b", "a", "cost").unwrap(),
                Some(Value::from(0.25))
            );
            assert_eq!(
                t.edge_attr("a", "c", "time").unwrap(),
                s.edge_attr("c", "a", "time").unwrap()
            );
            assert_eq!(t.node_attr("d", "level").unwrap(), Some(Value::from(7)));
            assert_eq!(content(&reverse(&t).unwrap()), content(&s));
        } else {
            let t = to_directed(&s).unwrap();
            for (u, v) in [("a", "b"), ("b", "a")] {
                assert_eq!(t.edge_attr(u, v, "time").unwrap(), Some(Value::from(5)));
            }
            assert_eq!(
                t.edge_attr("c", "c", "cost").unwrap(),
                Some(Value::from(-1.5))
            );
            assert_eq!(
                t.node_attr("a", "type").unwrap(),
                Some(Value::from("start"))
            );
        }
    }
}

#[test]
fn compose_updates_attributes_like_networkx() {
    let a = attributed(false);
    let mut g = Graph::undirected();
    g.add_nodes(["a", "e"]).unwrap();
    g.add_edge("a", "b", 9).unwrap_err();
    g.add_node("b").unwrap();
    g.add_edge("b", "a", 9).unwrap();
    g.set_node_attr("a", "type", "hub").unwrap();
    g.set_node_attr("e", "x", 1).unwrap();
    g.set_edge_attr("a", "b", "time", 6).unwrap();
    let b = g.commit("b");
    let t = compose(&a, &b).unwrap();
    assert_eq!(t.weight("a", "b").unwrap(), 9);
    assert_eq!(t.edge_attr("a", "b", "time").unwrap(), Some(Value::from(6)));
    assert_eq!(
        t.edge_attr("a", "b", "cost").unwrap(),
        Some(Value::from(0.25))
    );
    assert_eq!(t.node_attr("a", "type").unwrap(), Some(Value::from("hub")));
    assert_eq!(t.node_attr("e", "x").unwrap(), Some(Value::from(1)));
    assert_eq!(t.node_attr("d", "level").unwrap(), Some(Value::from(7)));
}

#[test]
fn multigraph_operators_keep_node_attributes_and_project_edges() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    g.set_node_attr("a", "type", "start").unwrap();
    g.add_parallel_edge("a", "b", None, 3, [("time", Value::from(1))])
        .unwrap();
    g.add_parallel_edge("a", "b", None, 2, [("time", Value::from(2))])
        .unwrap();
    let s = g.commit("multi");
    let t = subgraph(&s, &["a", "b"]).unwrap();
    assert!(!t.is_multigraph());
    assert_eq!(t.weight("a", "b").unwrap(), 2);
    assert_eq!(
        t.node_attr("a", "type").unwrap(),
        Some(Value::from("start"))
    );
    assert!(t.edge_attrs("a", "b").unwrap().is_empty());
}
