//! G2: static traversals and Dijkstra against independent oracles.

mod common;

use std::sync::Arc;

use chronograph_core::{Error, ErrorKind, Graph, bfs, dfs, shortest_path, sssp};
use common::{Model, Rng, assert_witness, random_model};

fn strings(v: Vec<Arc<str>>) -> Vec<String> {
    v.into_iter().map(|s| s.to_string()).collect()
}

/// Checks every distance, path and witness of `sssp(source)` against Bellman-Ford.
fn check_against_oracle(m: &Model, source: &str) {
    let snap = m.build().commit("");
    let paths = sssp(&snap, source).unwrap();
    let expected = m.distances(source);
    for (node, d) in &expected {
        assert_eq!(paths.distance_to(node).unwrap(), *d, "distance to {node}");
        match (d, paths.path_to(node).unwrap()) {
            (None, None) => {}
            (Some(d), Some(path)) => assert_witness(m, source, node, &path, *d),
            (d, p) => panic!("{node}: distance {d:?} but path {p:?}"),
        }
        let sp = shortest_path(&snap, source, node).unwrap();
        match (d, sp) {
            (None, None) => {}
            (Some(d), Some(path)) => assert_witness(m, source, node, &path, *d),
            (d, p) => panic!("shortest_path {node}: distance {d:?} but path {p:?}"),
        }
    }
    assert_eq!(strings(bfs(&snap, source).unwrap()), m.bfs(source));
    assert_eq!(strings(dfs(&snap, source).unwrap()), m.dfs(source));
}

#[test]
fn empty_graph() {
    let mut g = Graph::directed();
    let s = g.commit("empty");
    assert_eq!(s.node_count(), 0);
    assert!(s.nodes().is_empty() && s.edges().is_empty());
    assert_eq!(bfs(&s, "x").unwrap_err(), Error::NodeNotFound("x".into()));
    assert_eq!(sssp(&s, "x").unwrap_err().kind(), ErrorKind::NotFound);
    assert!(!s.has_node("") && !s.has_edge("a", "b"));
}

#[test]
fn singleton() {
    let mut g = Graph::undirected();
    g.add_node("solo").unwrap();
    let s = g.commit("");
    assert_eq!(strings(bfs(&s, "solo").unwrap()), ["solo"]);
    assert_eq!(strings(dfs(&s, "solo").unwrap()), ["solo"]);
    let p = sssp(&s, "solo").unwrap();
    assert_eq!(p.distance_to("solo").unwrap(), Some(0));
    assert_eq!(strings(p.path_to("solo").unwrap().unwrap()), ["solo"]);
    assert_eq!(
        strings(shortest_path(&s, "solo", "solo").unwrap().unwrap()),
        ["solo"]
    );
    assert_eq!(
        p.distance_to("other").unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[test]
fn disconnected_components() {
    let mut m = Model::new(true);
    for n in ["a", "b", "c", "x", "y"] {
        m.nodes.insert(n.into());
    }
    m.edges.insert(("a".into(), "b".into()), 1);
    m.edges.insert(("b".into(), "c".into()), 1);
    m.edges.insert(("x".into(), "y".into()), 1);
    check_against_oracle(&m, "a");
    let s = m.build().commit("");
    assert_eq!(shortest_path(&s, "a", "y").unwrap(), None);
    assert_eq!(sssp(&s, "a").unwrap().path_to("x").unwrap(), None);
}

#[test]
fn dense_random_graphs_match_bellman_ford() {
    let mut rng = Rng::new(11);
    for directed in [true, false] {
        for _ in 0..5 {
            let m = random_model(&mut rng, directed, 30, 600, 20);
            check_against_oracle(&m, "v000");
            check_against_oracle(&m, "v017");
        }
    }
}

#[test]
fn sparse_random_graphs_with_zero_weights_match_bellman_ford() {
    let mut rng = Rng::new(12);
    for directed in [true, false] {
        for _ in 0..40 {
            let m = random_model(&mut rng, directed, 25, 40, 3);
            check_against_oracle(&m, "v000");
        }
    }
}

#[test]
fn dag_layers() {
    let mut m = Model::new(true);
    let layers = 6;
    let width = 5;
    for l in 0..layers {
        for i in 0..width {
            m.nodes.insert(format!("L{l}-{i}"));
        }
    }
    let mut rng = Rng::new(3);
    for l in 0..layers - 1 {
        for i in 0..width {
            for j in 0..width {
                if rng.below(2) == 0 {
                    m.edges.insert(
                        (format!("L{l}-{i}"), format!("L{}-{j}", l + 1)),
                        rng.below(10),
                    );
                }
            }
        }
    }
    check_against_oracle(&m, "L0-0");
}

#[test]
fn self_loops_and_antiparallel_arcs() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "a", 0).unwrap();
    g.add_edge("a", "b", 5).unwrap();
    g.add_edge("b", "a", 1).unwrap();
    g.add_edge("b", "b", 7).unwrap();
    let s = g.commit("");
    assert_eq!(s.edge_count(), 4);
    assert_eq!(s.weight("a", "b").unwrap(), 5);
    assert_eq!(s.weight("b", "a").unwrap(), 1);
    let p = sssp(&s, "a").unwrap();
    assert_eq!(p.distance_to("b").unwrap(), Some(5));
    assert_eq!(strings(p.path_to("a").unwrap().unwrap()), ["a"]);
    assert_eq!(strings(bfs(&s, "b").unwrap()), ["b", "a"]);
    // Undirected: the antiparallel pair is one edge.
    let mut u = Graph::undirected();
    u.add_nodes(["a", "b"]).unwrap();
    u.add_edge("a", "b", 5).unwrap();
    assert_eq!(
        u.add_edge("b", "a", 1).unwrap_err(),
        Error::EdgeExists("b".into(), "a".into())
    );
}

#[test]
fn zero_weight_cycles_keep_witnesses_simple() {
    let mut m = Model::new(true);
    for n in ["s", "a", "b", "c", "t"] {
        m.nodes.insert(n.into());
    }
    for (u, v, w) in [
        ("s", "a", 0),
        ("a", "b", 0),
        ("b", "c", 0),
        ("c", "a", 0),
        ("c", "t", 0),
        ("t", "s", 0),
    ] {
        m.edges.insert((u.into(), v.into()), w);
    }
    check_against_oracle(&m, "s");
    check_against_oracle(&m, "b");
    let mut mu = m.clone();
    mu.directed = false;
    mu.edges = mu
        .edges
        .into_iter()
        .map(|((u, v), w)| (if u <= v { (u, v) } else { (v, u) }, w))
        .collect();
    check_against_oracle(&mu, "c");
}

#[test]
fn equal_cost_alternatives_use_the_documented_tie_policy() {
    // s→a→t and s→b→t both cost 2. Neighbors are relaxed in ID order and heap ties break by
    // ID, so `a` settles first and claims `t`; `b` cannot strictly improve it.
    let mut g = Graph::directed();
    g.add_nodes(["t", "b", "s", "a"]).unwrap();
    g.add_edges([("s", "b", 1), ("b", "t", 1), ("s", "a", 1), ("a", "t", 1)])
        .unwrap();
    let s = g.commit("");
    assert_eq!(
        strings(sssp(&s, "s").unwrap().path_to("t").unwrap().unwrap()),
        ["s", "a", "t"]
    );
    assert_eq!(
        strings(shortest_path(&s, "s", "t").unwrap().unwrap()),
        ["s", "a", "t"]
    );
    // Zero-weight tie: s→z (0) and s→y (0), both reach t with cost 1.
    let mut g = Graph::directed();
    g.add_nodes(["s", "y", "z", "t"]).unwrap();
    g.add_edges([("s", "z", 0), ("s", "y", 0), ("z", "t", 1), ("y", "t", 1)])
        .unwrap();
    let s = g.commit("");
    assert_eq!(
        strings(sssp(&s, "s").unwrap().path_to("t").unwrap().unwrap()),
        ["s", "y", "t"]
    );
}

#[test]
fn unicode_ids_are_exact_and_sorted_by_utf8_bytes() {
    let ids = [
        "東京",
        "名古屋",
        "Ωmega",
        "e\u{301}",
        "\u{e9}",
        "🚄",
        "Z",
        "a",
        "ä",
    ];
    let mut g = Graph::directed();
    g.add_nodes(ids).unwrap();
    // No normalization: decomposed and precomposed "é" are different nodes.
    assert_eq!(g.node_count(), ids.len());
    g.add_edge("東京", "名古屋", 3).unwrap();
    g.add_edge("名古屋", "e\u{301}", 1).unwrap();
    g.add_edge("東京", "\u{e9}", 10).unwrap();
    g.add_edge("東京", "🚄", 0).unwrap();
    let s = g.commit("ユニコード");
    let mut expected: Vec<&str> = ids.to_vec();
    expected.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    assert_eq!(strings(s.nodes()), expected);
    assert_eq!(s.message(), "ユニコード");
    let p = sssp(&s, "東京").unwrap();
    assert_eq!(p.distance_to("e\u{301}").unwrap(), Some(4));
    assert_eq!(p.distance_to("\u{e9}").unwrap(), Some(10));
    let n: Vec<String> = s
        .neighbors("東京")
        .unwrap()
        .into_iter()
        .map(|(n, _)| n.to_string())
        .collect();
    let mut sorted = n.clone();
    sorted.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    assert_eq!(n, sorted);
}

#[test]
fn two_maximum_weights_sum_exactly() {
    let w = u64::MAX;
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", w), ("b", "c", w)]).unwrap();
    let s = g.commit("");
    let p = sssp(&s, "a").unwrap();
    assert_eq!(p.distance_to("c").unwrap(), Some(2 * w as u128));
    assert_eq!(p.distance_to("c").unwrap(), Some((1u128 << 65) - 2));
}

#[test]
fn deep_chain_traversals_are_iterative() {
    let n = 100_000usize;
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(|i| format!("c{i:06}"))).unwrap();
    g.add_edges((1..n).map(|i| (format!("c{:06}", i - 1), format!("c{i:06}"), 1)))
        .unwrap();
    let s = g.commit("chain");
    let order = dfs(&s, "c000000").unwrap();
    assert_eq!(order.len(), n);
    assert_eq!(&*order[n - 1], "c099999");
    assert_eq!(bfs(&s, "c000000").unwrap().len(), n);
    let p = sssp(&s, "c000000").unwrap();
    let path = p.path_to("c099999").unwrap().unwrap();
    assert_eq!(path.len(), n);
    assert_eq!(p.distance_to("c099999").unwrap(), Some(n as u128 - 1));
    assert_eq!(
        shortest_path(&s, "c000000", "c099999")
            .unwrap()
            .unwrap()
            .len(),
        n
    );
}

#[test]
fn static_results_do_not_depend_on_insertion_order() {
    let mut rng = Rng::new(99);
    for directed in [true, false] {
        let m = random_model(&mut rng, directed, 40, 160, 4);
        let reference = {
            let s = m.build().commit("");
            let p = sssp(&s, "v000").unwrap();
            let paths: Vec<_> = m.nodes.iter().map(|n| p.path_to(n).unwrap()).collect();
            (
                strings(bfs(&s, "v000").unwrap()),
                strings(dfs(&s, "v000").unwrap()),
                paths,
                s.edges(),
            )
        };
        for round in 0..6 {
            let mut nodes: Vec<&String> = m.nodes.iter().collect();
            rng.shuffle(&mut nodes);
            let mut edges: Vec<(String, String, u64)> = m
                .edges
                .iter()
                .map(|((u, v), w)| {
                    if !directed && rng.below(2) == 0 {
                        (v.clone(), u.clone(), *w)
                    } else {
                        (u.clone(), v.clone(), *w)
                    }
                })
                .collect();
            rng.shuffle(&mut edges);
            let mut g = Graph::new(directed);
            if round % 2 == 0 {
                for n in &nodes {
                    g.add_node(n).unwrap();
                }
                for (u, v, w) in &edges {
                    g.add_edge(u, v, *w).unwrap();
                }
            } else {
                g.add_nodes(nodes.iter()).unwrap();
                g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
                    .unwrap();
            }
            let s = g.commit("");
            let p = sssp(&s, "v000").unwrap();
            let paths: Vec<_> = m.nodes.iter().map(|n| p.path_to(n).unwrap()).collect();
            assert_eq!(strings(bfs(&s, "v000").unwrap()), reference.0);
            assert_eq!(strings(dfs(&s, "v000").unwrap()), reference.1);
            assert_eq!(paths, reference.2, "witnesses depend on insertion order");
            assert_eq!(s.edges(), reference.3);
        }
    }
}

#[test]
fn incident_edge_cleanup_and_no_resurrection() {
    for directed in [true, false] {
        let mut g = Graph::new(directed);
        g.add_nodes(["hub", "a", "b", "c"]).unwrap();
        g.add_edges([
            ("hub", "a", 1),
            ("b", "hub", 2),
            ("hub", "hub", 3),
            ("c", "a", 4),
        ])
        .unwrap();
        let before = g.commit("before");
        let mut g = before.branch();
        g.remove_node("hub").unwrap();
        assert_eq!(g.edge_count(), 1);
        assert!(!g.has_edge("hub", "a") && !g.has_edge("b", "hub"));
        g.add_node("hub").unwrap();
        let after = g.commit("restored");
        assert!(after.neighbors("hub").unwrap().is_empty());
        assert!(after.predecessors("hub").unwrap().is_empty());
        assert_eq!(after.edge_count(), 1);
        assert!(
            sssp(&after, "hub")
                .unwrap()
                .distance_to("a")
                .unwrap()
                .is_none()
        );
        assert_eq!(before.edge_count(), 4, "snapshot must be unaffected");
    }
}
