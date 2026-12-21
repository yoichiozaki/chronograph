//! Graph operators of the algorithm library: exact block weights, attribute preservation.

use std::sync::Arc;

use chronograph_core::algorithms::quotient_graph;
use chronograph_core::{Error, ErrorKind, Graph, Snapshot};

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
