//! Generators of the algorithm library: tiny probabilities, size limits, geometric graphs and
//! degenerate sizes.

use chronograph_core::Snapshot;
use chronograph_core::algorithms::generators::{
    gnp_random_graph, planted_partition_graph, random_geometric_graph, stochastic_block_model,
};

fn no_self_loops(s: &Snapshot) -> bool {
    s.edges().iter().all(|(u, v, _)| u != v)
}

/// Below `p = 2^-53`, `1 - p` rounds to 1 and its logarithm to 0: the geometric skips once
/// became zero (dense graphs, self-loops, endpoints beyond the last node).
#[test]
fn tiny_probabilities_give_empty_graphs() {
    for p in [1e-17, 1e-20, 1e-100, 1e-300, f64::MIN_POSITIVE, 5e-324] {
        for seed in 0..20 {
            for directed in [false, true] {
                let s = gnp_random_graph(4, p, seed, directed).unwrap();
                assert_eq!((s.node_count(), s.edge_count()), (4, 0), "p = {p:e}");
                let s = stochastic_block_model(&[4, 3], &[vec![p, p], vec![p, p]], seed, directed)
                    .unwrap();
                assert_eq!((s.node_count(), s.edge_count()), (7, 0), "p = {p:e}");
            }
            let s = planted_partition_graph(3, 4, p, p, seed).unwrap();
            assert_eq!((s.node_count(), s.edge_count()), (12, 0), "p = {p:e}");
        }
    }
}

#[test]
fn small_probabilities_keep_the_expected_density() {
    // 200 nodes: 19900 pairs (39800 ordered); p = 1e-3 expects 19.9 (39.8) edges per graph.
    for directed in [false, true] {
        let pairs = if directed { 39800.0 } else { 19900.0 };
        let mut total = 0;
        for seed in 0..50 {
            let s = gnp_random_graph(200, 1e-3, seed, directed).unwrap();
            assert_eq!(s.node_count(), 200);
            assert!(no_self_loops(&s));
            total += s.edge_count();
        }
        let mean = total as f64 / 50.0;
        let want = pairs * 1e-3;
        assert!((mean - want).abs() < 0.2 * want, "mean {mean}, want {want}");
    }
    let mut total = 0;
    for seed in 0..50 {
        let s = stochastic_block_model(
            &[100, 100],
            &[vec![2e-3, 1e-3], vec![1e-3, 2e-3]],
            seed,
            false,
        )
        .unwrap();
        assert!(no_self_loops(&s));
        total += s.edge_count();
    }
    // 2 * 4950 * 2e-3 + 10000 * 1e-3 = 29.8 edges per graph.
    let mean = total as f64 / 50.0;
    assert!((mean - 29.8).abs() < 0.2 * 29.8, "mean {mean}");
}

/// Two points 0.418 apart (seed 9) must be joined at radius 0.45: cells of width 1/3 put them
/// two cells apart, outside the searched neighborhood.
#[test]
fn geometric_graphs_join_points_two_narrow_cells_apart() {
    let s = random_geometric_graph(2, 0.45, 9).unwrap();
    assert_eq!(s.edge_count(), 1);
    for radius in [0.3, 0.4, 0.45] {
        let mut last = 0;
        for n in [50, 100, 200] {
            let s = random_geometric_graph(n, radius, 1).unwrap();
            assert!(s.edge_count() >= last);
            last = s.edge_count();
        }
    }
}
