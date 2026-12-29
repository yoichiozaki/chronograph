//! Link prediction of the algorithm library: working memory and undefined or empty sums.

use std::collections::VecDeque;

use chronograph_core::algorithms::{
    adamic_adar_index, common_neighbor_centrality, harmonic_centrality, resource_allocation_index,
    simrank_similarity, simrank_similarity_of,
};
use chronograph_core::{Error, Graph, Snapshot};

/// Hop distances from `s` by an independent breadth-first search.
fn hops(s: &Snapshot, from: &str) -> std::collections::BTreeMap<String, usize> {
    let mut dist = std::collections::BTreeMap::from([(from.to_string(), 0)]);
    let mut queue = VecDeque::from([from.to_string()]);
    while let Some(x) = queue.pop_front() {
        let d = dist[&x];
        for (y, _) in s.neighbors(&x).unwrap() {
            if !dist.contains_key(&*y) {
                dist.insert(y.to_string(), d + 1);
                queue.push_back(y.to_string());
            }
        }
    }
    dist
}

/// A distance vector per first node once stayed alive for the whole call: a linear list of
/// pairs on an edgeless graph of 100,000 nodes needed 160 GB, even with `alpha = 1`.
#[test]
fn common_neighbor_centrality_keeps_linear_working_memory() {
    let n = 100_000;
    let names: Vec<String> = (0..n).map(|i| format!("v{i:06}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    let empty = g.commit("edgeless");
    let pairs: Vec<(&str, &str)> = (0..n)
        .map(|i| (names[i].as_str(), names[(i + 1) % n].as_str()))
        .collect();
    for alpha in [1.0, 0.5] {
        let scores = common_neighbor_centrality(&empty, Some(&pairs), alpha).unwrap();
        assert_eq!(scores.len(), n);
        assert!(scores.iter().all(|&(_, _, x)| x == 0.0));
    }
    // Scores and their order against independent distances, with interleaved first nodes.
    let mut g = Graph::undirected();
    g.add_nodes(names[..12].iter().map(String::as_str)).unwrap();
    for i in 0..12 {
        for j in i + 1..12 {
            if (i * 7 + j * 3) % 5 == 0 {
                g.add_edge(&names[i], &names[j], 1).unwrap();
            }
        }
    }
    let s = g.commit("sparse");
    let pairs: Vec<(&str, &str)> = (0..30)
        .map(|k| {
            (
                names[(k * 5) % 12].as_str(),
                names[(k * 7 + 1) % 12].as_str(),
            )
        })
        .filter(|(u, v)| u != v)
        .collect();
    for alpha in [0.0, 0.3, 1.0] {
        let scores = common_neighbor_centrality(&s, Some(&pairs), alpha).unwrap();
        assert_eq!(scores.len(), pairs.len());
        for ((u, v, score), (a, b)) in scores.iter().zip(&pairs) {
            assert_eq!((&**u, &**v), (*a, *b));
            let cn = s
                .neighbors(a)
                .unwrap()
                .iter()
                .filter(|(x, _)| s.has_edge(x, b) && &**x != *a && &**x != *b)
                .count() as f64;
            let want = match hops(&s, a).get(*b) {
                Some(&d) => alpha * cn + (1.0 - alpha) * 12.0 / d as f64,
                None => alpha * cn,
            };
            assert!((score - want).abs() < 1e-12, "{a} {b}: {score} != {want}");
        }
    }
}

/// The only neighbor of `a` has degree 1, and `1 / ln(1)` once gave `inf`.
#[test]
fn adamic_adar_of_a_node_with_itself_can_be_undefined() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let undefined = adamic_adar_index(&g.commit("edge"), Some(&[("a", "a")]));
    assert!(matches!(undefined, Err(Error::InvalidArgument(_))));
    g.add_edge("b", "c", 1).unwrap();
    let path = g.commit("path");
    let scores = adamic_adar_index(&path, Some(&[("a", "a"), ("a", "c")])).unwrap();
    for (_, _, score) in scores {
        assert!((score - 1.0 / 2f64.ln()).abs() < 1e-15);
    }
}

#[test]
fn empty_sums_have_no_sign() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    let s = g.commit("isolated");
    let zeros = [
        harmonic_centrality(&s, false)["a"],
        adamic_adar_index(&s, None).unwrap()[0].2,
        resource_allocation_index(&s, None).unwrap()[0].2,
        simrank_similarity(&s, 0.9, 10, 1e-4, false).unwrap()["a"]["b"],
    ];
    assert_eq!(zeros.map(f64::to_bits), [0; 4]);
    // A source has no in-neighbors, but it has edges.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let similar = simrank_similarity(&g.commit("arc"), 0.9, 10, 1e-4, false).unwrap();
    assert_eq!(similar["a"]["b"].to_bits(), 0);
}

/// Matrices of all nodes once took 240 GB here.
#[test]
fn simrank_takes_memory_for_nodes_with_edges_only() {
    let mut g = Graph::directed();
    let edges = [("a", "c"), ("b", "c"), ("a", "d"), ("d", "b"), ("c", "b")];
    g.add_nodes(["a", "b", "c", "d", "z"]).unwrap();
    g.add_edges(edges.map(|(u, v)| (u, v, 2))).unwrap();
    let small = g.commit("small");
    let names: Vec<String> = (0..100_000).map(|i| format!("v{i:06}")).collect();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    let large = g.commit("large");
    let all = simrank_similarity(&small, 0.9, 100, 1e-6, false).unwrap();
    for (u, row) in &all {
        for (v, x) in row {
            for s in [&small, &large] {
                let one = simrank_similarity_of(s, Some(u), Some(v), 0.9, 100, 1e-6, false);
                assert_eq!(one.unwrap()[u][v].to_bits(), x.to_bits(), "{u} {v}");
            }
        }
        let of = |s, t| simrank_similarity_of(&small, s, t, 0.9, 100, 1e-6, false).unwrap();
        assert_eq!(of(Some(u), None)[u], *row);
        assert!(of(None, Some(u)).iter().all(|(v, x)| x[u] == all[v][u]));
    }
}
