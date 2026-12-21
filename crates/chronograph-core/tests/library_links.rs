//! Link prediction of the algorithm library: the working memory of common-neighbor centrality.

use std::collections::VecDeque;

use chronograph_core::algorithms::common_neighbor_centrality;
use chronograph_core::{Graph, Snapshot};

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
