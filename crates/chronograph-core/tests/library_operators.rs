//! Graph operators of the algorithm library: exact block weights, attribute preservation.

use std::collections::HashMap;
use std::sync::Arc;

use chronograph_core::algorithms::generators::{
    complete_graph, empty_graph, path_graph, star_graph,
};
use chronograph_core::algorithms::{
    arc_values, cartesian_product, complement, compose, connected_double_edge_swap, disjoint_union,
    double_edge_swap, edge_subgraph, ego_graph, is_connected, lattice_reference,
    lexicographic_product, line_graph, modularity, omega, power, quotient_graph, random_reference,
    relabel_nodes, reverse, sigma, strong_product, subgraph, tensor_product, to_directed, union,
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
fn attributes_are_read_in_versions_that_use_few_of_their_handles() {
    for multigraph in [false, true] {
        let mut g = if multigraph {
            Graph::new_multi(true)
        } else {
            Graph::new(true)
        };
        let gone: Vec<String> = (0..2_000).map(|i| format!("gone{i}")).collect();
        g.add_nodes(&gone).unwrap();
        g.remove_nodes(&gone).unwrap();
        g.add_nodes(["b", "a", "c"]).unwrap();
        g.set_node_attr("a", "color", "red").unwrap();
        for (u, v, cost) in [("b", "a", 7), ("a", "c", 5)] {
            if multigraph {
                g.add_parallel_edge(u, v, None, 1, [("cost", Value::Int(cost))])
                    .unwrap();
            } else {
                g.add_edge_with_attrs(u, v, 1, [("cost", Value::Int(cost))])
                    .unwrap();
            }
        }
        let s = g.commit("few nodes");
        assert_eq!(arc_values(&s, "cost", false).unwrap(), [5.0, 7.0]);
        let r = reverse(&s).unwrap();
        assert_eq!(r.node_attr("a", "color"), Ok(Some(Value::from("red"))));
        if !multigraph {
            assert_eq!(r.edge_attr("a", "b", "cost"), Ok(Some(Value::Int(7))));
            assert_eq!(r.edge_attr("c", "a", "cost"), Ok(Some(Value::Int(5))));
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

/// Runs `f` on another thread and fails if it does not return in ten minutes. What it guards
/// against takes hours; a busy machine takes minutes for what usually takes seconds.
fn in_time<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(600))
        .expect("the call did not return in ten minutes")
}

/// `(node, degree)` with self-loops counted twice, and the sorted weights.
fn degrees_and_weights(s: &Snapshot) -> (Vec<(String, usize)>, Vec<u64>) {
    let mut degree: std::collections::BTreeMap<String, usize> =
        s.nodes().iter().map(|v| (v.to_string(), 0)).collect();
    let mut weights = Vec::new();
    for (u, v, w) in s.edges() {
        *degree.get_mut(&*u).unwrap() += 1;
        *degree.get_mut(&*v).unwrap() += 1;
        weights.push(w);
    }
    weights.sort_unstable();
    (degree.into_iter().collect(), weights)
}

/// Node IDs and weighted edges.
type Case<'a> = (&'a [&'a str], &'a [(&'a str, &'a str, u64)]);

/// Graphs without two disjoint edges admit no swap: every draw is rejected, and the reference
/// graphs must still return (once they looped forever).
#[test]
fn reference_graphs_terminate_without_admissible_swaps() {
    let cases: [Case; 3] = [
        // A star.
        (
            &["h", "x", "y", "z"],
            &[("h", "x", 1), ("h", "y", 2), ("h", "z", 3)],
        ),
        // Two incident edges and isolated nodes.
        (&["a", "b", "c", "d"], &[("a", "b", 1), ("b", "c", 2)]),
        // Self-loops and one edge.
        (
            &["a", "b", "c", "d"],
            &[("a", "a", 1), ("b", "b", 2), ("c", "c", 3), ("a", "b", 4)],
        ),
    ];
    for (nodes, edges) in cases {
        let (nodes, edges): (Vec<String>, Vec<(String, String, u64)>) = (
            nodes.iter().map(|v| v.to_string()).collect(),
            edges
                .iter()
                .map(|&(u, v, w)| (u.into(), v.into(), w))
                .collect(),
        );
        in_time(move || {
            let mut g = Graph::undirected();
            g.add_nodes(nodes.iter().map(String::as_str)).unwrap();
            g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
                .unwrap();
            let s = g.commit("input");
            for niter in [0, 1, 5] {
                for connectivity in [false, true] {
                    for seed in 0..5 {
                        for t in [
                            random_reference(&s, niter, connectivity, seed).unwrap(),
                            lattice_reference(&s, niter, connectivity, seed).unwrap(),
                        ] {
                            assert_eq!(edge_list(&t), edge_list(&s));
                        }
                    }
                }
            }
            for result in [sigma(&s, 1, 1, 0), omega(&s, 1, 1, 0)] {
                let err = result.unwrap_err();
                assert!(
                    matches!(err, Error::InvalidArgument(_) | Error::NotConnected(_)),
                    "{err:?}"
                );
            }
        });
    }
    // Zero clustering is reported, not divided by.
    let star = graph(false, &[("h", "x", 1), ("h", "y", 1), ("h", "z", 1)]);
    for result in [sigma(&star, 1, 1, 0), omega(&star, 1, 1, 0)] {
        assert!(
            matches!(result, Err(Error::InvalidArgument(_))),
            "{result:?}"
        );
    }
}

/// Rounds without attempts draw nothing, so that no cancellation stopped `niter * m` of them.
#[test]
fn reference_graphs_without_attempts_return_at_once() {
    let same = in_time(|| {
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b", "c", "d", "e", "f"]).unwrap();
        g.add_edges([("a", "b", 1), ("c", "d", 2)]).unwrap();
        let s = g.commit("sparse");
        [false, true].iter().all(|&connectivity| {
            [random_reference, lattice_reference].iter().all(|make| {
                edge_list(&make(&s, usize::MAX, connectivity, 0).unwrap()) == edge_list(&s)
            })
        })
    });
    assert!(same);
}

/// With fewer than two edges the number of edges was once reported instead.
#[test]
fn connected_swaps_need_a_connected_graph_whatever_its_edges() {
    let edges = [("a", "b", 1), ("c", "d", 1)];
    for m in 0..=2 {
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b", "c", "d"]).unwrap();
        g.add_edges(edges[..m].iter().copied()).unwrap();
        let result = connected_double_edge_swap(&g.commit("four"), 1, 0);
        assert!(matches!(result, Err(Error::NotConnected(_))), "{m} edges");
    }
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let result = connected_double_edge_swap(&g.commit("three"), 1, 0);
    assert!(matches!(result, Err(Error::InvalidArgument(_))));
}

#[test]
fn reference_graphs_keep_degrees() {
    let mut rng = 1u64;
    let mut next = move |k: u64| {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (rng >> 33) % k
    };
    for trial in 0..6 {
        let mut edges = Vec::new();
        let names: Vec<String> = (0..12).map(|i| format!("v{i:02}")).collect();
        for i in 0..12 {
            for j in i + 1..12 {
                if next(4) == 0 || j == i + 1 {
                    edges.push((names[i].clone(), names[j].clone(), next(9) + 1));
                }
            }
        }
        let mut g = Graph::undirected();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
            .unwrap();
        let s = g.commit("input");
        for t in [
            random_reference(&s, 3, true, trial).unwrap(),
            lattice_reference(&s, 3, true, trial).unwrap(),
            random_reference(&s, 3, false, trial).unwrap(),
        ] {
            assert_eq!(degrees_and_weights(&t), degrees_and_weights(&s));
        }
    }
}

/// Two self-loops `(a, a), (b, b)` would both become the edge `(a, b)`: a swap must never merge
/// them (once one copy was lost with its weight and the degrees changed).
#[test]
fn double_swaps_keep_degrees_and_weights_with_self_loops() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "a", 2), ("b", "b", 3)]).unwrap();
    let loops = g.commit("two loops");
    for seed in 0..20 {
        let result = double_edge_swap(&loops, 1, 100, seed);
        assert!(
            matches!(result, Err(Error::NoConvergence(100))),
            "{result:?}"
        );
    }
    let s = graph(
        false,
        &[
            ("a", "a", 2),
            ("b", "b", 3),
            ("a", "c", 1),
            ("b", "d", 1),
            ("c", "d", 1),
        ],
    );
    for seed in 0..40 {
        for nswap in [1, 3, 10] {
            let (t, kept) = connected_double_edge_swap(&s, nswap, seed).unwrap();
            assert!(kept <= nswap);
            assert_eq!(degrees_and_weights(&t), degrees_and_weights(&s));
            assert!(is_connected(&t).unwrap());
        }
    }
    let mut state = 7u64;
    let mut next = move |k: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % k
    };
    for trial in 0..20 {
        let names: Vec<String> = (0..8).map(|i| format!("v{i}")).collect();
        let mut edges = Vec::new();
        for i in 0..8 {
            for j in i..8 {
                if next(3) == 0 {
                    edges.push((names[i].clone(), names[j].clone(), next(5) + 1));
                }
            }
        }
        let mut g = Graph::undirected();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
            .unwrap();
        let s = g.commit("random");
        if s.edge_count() < 2 {
            continue;
        }
        for nswap in 1..6 {
            if let Ok(t) = double_edge_swap(&s, nswap, 500, trial) {
                assert_eq!(degrees_and_weights(&t), degrees_and_weights(&s));
                assert_eq!(t.edge_count(), s.edge_count());
            }
        }
    }
}

/// Every node of a power is joined to those within `k` hops, whatever the weights, by an edge of
/// weight 1, and the work follows the size of these neighborhoods: two arrays of all nodes were
/// once made and read for every node, also for `k = 1`.
#[test]
fn powers_join_nodes_within_k_hops() {
    let s = graph(
        false,
        &[
            ("a", "b", 7),
            ("b", "c", 0),
            ("c", "d", 2),
            ("d", "a", 5),
            ("d", "e", 1),
            ("e", "e", 3),
            ("f", "f", 1),
            ("g", "h", 9),
        ],
    );
    let names: Vec<String> = s.nodes().iter().map(|v| v.to_string()).collect();
    let n = names.len();
    // Hop distances by relaxing every edge n times.
    let mut hops = vec![vec![n; n]; n];
    let at = |v: &str| names.iter().position(|x| x == v).unwrap();
    for (from, row) in hops.iter_mut().enumerate() {
        row[from] = 0;
        for _ in 0..n {
            for (u, v, _) in s.edges() {
                let (u, v) = (at(&u), at(&v));
                row[u] = row[u].min(row[v] + 1);
                row[v] = row[v].min(row[u] + 1);
            }
        }
    }
    for k in 1..=5 {
        let want: Vec<(String, String, u64)> = (0..n)
            .flat_map(|u| (u + 1..n).map(move |v| (u, v)))
            .filter(|&(u, v)| hops[u][v] <= k)
            .map(|(u, v)| (names[u].clone(), names[v].clone(), 1))
            .collect();
        let p = power(&s, k as u128).unwrap();
        assert_eq!(edge_list(&p), want, "k = {k}");
        assert_eq!(p.node_count(), n);
    }
    let n = 300_000;
    for k in [1, 2] {
        let p = in_time(move || power(&path_graph(n, false).unwrap(), k).unwrap());
        assert_eq!(p.edge_count(), (1..=k as usize).map(|d| n - d).sum());
    }
}

/// A product of two modest graphs can have more nodes than a version holds, or more edges than
/// memory does. Both were once found out by filling the memory.
#[test]
fn impossible_products_raise_size_errors() {
    type Operator = fn(&Snapshot, &Snapshot, &str) -> Result<Snapshot, Error>;
    let products: [Operator; 4] = [
        cartesian_product,
        tensor_product,
        strong_product,
        lexicographic_product,
    ];
    let many = empty_graph(70_000, false).unwrap();
    for product in products {
        let err = product(&many, &many, ",").unwrap_err();
        assert_eq!(err, Error::CapacityExceeded);
    }
    let edges = Error::Overflow("edge count");
    let (dense, more) = (
        complete_graph(300, false).unwrap(),
        empty_graph(300_000, false).unwrap(),
    );
    // A self-loop joins all nodes of its copy of the second factor.
    let names: Vec<String> = (0..300).map(|i| i.to_string()).collect();
    let loops: Vec<(&str, &str, u64)> = names.iter().map(|v| (&**v, &**v, 1)).collect();
    for first in [&dense, &graph(false, &loops)] {
        assert_eq!(lexicographic_product(first, &more, ",").unwrap_err(), edges);
    }
    // Two terabytes: nothing refuses them where the system promises memory that it does not have,
    // as macOS does.
    if Vec::<u8>::new().try_reserve_exact(1 << 40).is_err() {
        assert_eq!(complement(&more).unwrap_err(), edges);
        let star = star_graph(300_000).unwrap();
        assert_eq!(line_graph(&star, ",").unwrap_err(), edges);
    }
}

/// Of several faults the first in the order of the blocks is reported, and an empty block or a
/// missing node only when no node is unknown or there twice.
#[test]
fn faults_of_partitions_are_told_apart() {
    let s = path_graph(3, false).unwrap();
    let text = |e: Error| e.to_string();
    let quotient = |blocks: &[Vec<&str>]| text(quotient_graph(&s, blocks, true).unwrap_err());
    let quality = |blocks: &[Vec<&str>]| text(modularity(&s, blocks, 1.0, true).unwrap_err());
    let twice = [vec![], vec!["0", "1"], vec!["1", "x"]];
    assert!(quotient(&twice).ends_with("\"1\" is in two blocks"));
    assert!(quality(&twice).ends_with("the communities are not a partition: \"1\" appears twice"));
    let unknown = [vec![], vec!["0", "x"], vec!["0"]];
    for got in [quotient(&unknown), quality(&unknown)] {
        assert_eq!(got, text(Error::NodeNotFound("x".into())));
    }
    let empty = [vec!["0"], vec![]];
    assert!(
        quotient(&empty).ends_with("block 1 is empty: every block needs a member to name its node")
    );
    assert!(quality(&empty).ends_with("the communities are not a partition: some node is in none"));
    assert!(quotient(&[vec!["0"]]).ends_with("the blocks must partition the nodes"));
    assert!(modularity(&s, &[vec!["0", "1", "2"], vec![]], 1.0, true).is_ok());
}
