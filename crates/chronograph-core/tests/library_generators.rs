//! Generators of the algorithm library: tiny probabilities, size limits, geometric graphs and
//! degenerate sizes.

use chronograph_core::algorithms::generators::{
    balanced_tree, barbell_graph, binomial_tree, caveman_graph, complete_bipartite_graph,
    complete_graph, complete_multipartite_graph, cycle_graph, empty_graph, full_rary_tree,
    gnm_random_graph, gnp_random_graph, grid_2d_graph, havel_hakimi_graph, hypercube_graph,
    ladder_graph, lollipop_graph, newman_watts_strogatz_graph, path_graph, planted_partition_graph,
    powerlaw_cluster_graph, random_geometric_graph, random_labeled_tree, random_regular_graph,
    random_tournament, star_graph, stochastic_block_model, turan_graph, watts_strogatz_graph,
};
use chronograph_core::{Error, Snapshot};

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

/// A node reached by a triangle was once counted again when an attachment drew it, so a new node
/// got fewer than `m` edges.
#[test]
fn every_new_node_of_a_powerlaw_cluster_graph_gets_m_edges() {
    for (n, m) in [
        (3, 3),
        (4, 3),
        (5, 3),
        (8, 4),
        (10, 5),
        (30, 5),
        (60, 1),
        (100, 10),
    ] {
        for p in [0.0, 0.3, 0.5, 1.0] {
            for seed in 0..10 {
                let s = powerlaw_cluster_graph(n, m, p, seed).unwrap();
                let mut earlier = vec![0; n];
                for (u, v, _) in s.edges() {
                    let (u, v): (usize, usize) = (u.parse().unwrap(), v.parse().unwrap());
                    assert_ne!(u, v);
                    earlier[u.max(v)] += 1;
                }
                let want: Vec<usize> = (0..n).map(|v| if v < m { 0 } else { m }).collect();
                assert_eq!(earlier, want, "n = {n}, m = {m}, p = {p}, seed {seed}");
            }
        }
    }
}

/// Pairing stubs at random hardly ever fills a dense graph: 1,000 attempts once failed for a
/// degree of 38 on 40 nodes and called the degree invalid.
#[test]
fn random_regular_graphs_exist_for_every_feasible_degree() {
    let mut cases: Vec<(usize, usize)> =
        (1..=11).flat_map(|n| (0..n).map(move |d| (n, d))).collect();
    cases.extend([
        (40, 19),
        (40, 36),
        (40, 37),
        (40, 38),
        (40, 39),
        (61, 58),
        (61, 30),
    ]);
    for (n, d) in cases {
        for seed in 0..5 {
            let made = random_regular_graph(d, n, seed);
            if n * d % 2 == 1 {
                assert!(matches!(made, Err(Error::InvalidArgument(_))));
                continue;
            }
            let s = made.unwrap();
            assert_eq!((s.node_count(), s.edge_count()), (n, n * d / 2));
            assert!(no_self_loops(&s));
            for v in s.nodes() {
                assert_eq!(s.neighbors(&v).unwrap().len(), d, "{d} on {n}, seed {seed}");
            }
            assert_eq!(s.edges(), random_regular_graph(d, n, seed).unwrap().edges());
        }
    }
}

/// Impossible sizes once wrapped to empty graphs or panicked while reserving memory; they must
/// raise size errors before anything is enumerated. One version holds `2^32 - 2` nodes, one less
/// than a lineage has names for.
#[test]
fn impossible_sizes_raise_size_errors() {
    let big = usize::MAX;
    let beyond = u32::MAX as usize;
    let zeros = vec![vec![0.0, 0.0], vec![0.0, 0.0]];
    let capacity: Vec<(&str, Result<Snapshot, Error>)> = vec![
        ("bipartite", complete_bipartite_graph(1, big)),
        ("bipartite", complete_bipartite_graph(beyond, 0)),
        (
            "block model",
            stochastic_block_model(&[big, 1], &zeros, 0, false),
        ),
        (
            "block model",
            stochastic_block_model(&[beyond - 1, 1], &zeros, 0, true),
        ),
        ("empty", empty_graph(1 << 63, false)),
        ("empty", empty_graph(beyond, true)),
        ("path", path_graph(beyond, false)),
        ("cycle", cycle_graph(beyond, false)),
        ("star", star_graph(big)),
        ("star", star_graph(beyond - 1)),
        ("grid", grid_2d_graph(1 << 32, 1 << 32)),
        ("ladder", ladder_graph(big / 2 + 1)),
        ("barbell", barbell_graph(big / 2, 3)),
        ("lollipop", lollipop_graph(3, big)),
        ("caveman", caveman_graph(big, 2)),
        ("multipartite", complete_multipartite_graph(&[big, big])),
        ("gnp", gnp_random_graph(beyond, 0.0, 0, false)),
        ("gnm", gnm_random_graph(beyond, 0, 0, false)),
        ("regular", random_regular_graph(2, beyond, 0)),
        ("tournament", random_tournament(beyond, 0)),
        ("tree", random_labeled_tree(beyond, 0)),
        ("tree", full_rary_tree(2, beyond)),
        ("tree", balanced_tree(2, 31)),
        ("tree", balanced_tree(2, big)),
        ("tree", balanced_tree(1, beyond - 1)),
        ("tree", balanced_tree(1, big)),
        ("tree", balanced_tree(big, 1)),
        ("tree", binomial_tree(32)),
        ("tree", binomial_tree(big)),
        ("hypercube", hypercube_graph(32)),
        ("hypercube", hypercube_graph(big)),
        ("cluster", powerlaw_cluster_graph(beyond, 1, 0.5, 0)),
        ("small world", watts_strogatz_graph(beyond, 0, 0.5, 0)),
        (
            "small world",
            newman_watts_strogatz_graph(beyond, 0, 0.5, 0),
        ),
        ("geometric", random_geometric_graph(beyond, 0.0, 0)),
    ];
    for (what, result) in capacity {
        assert_eq!(result.unwrap_err(), Error::CapacityExceeded, "{what}");
    }
    let edges: Vec<(&str, Result<Snapshot, Error>)> = vec![
        ("tournament", random_tournament(1 << 31, 0)),
        ("complete", complete_graph(1 << 31, false)),
        ("complete", complete_graph(beyond - 1, true)),
        ("gnm", gnm_random_graph(1 << 31, 1 << 60, 0, true)),
        ("gnp", gnp_random_graph(1 << 31, 0.5, 0, false)),
        ("bipartite", complete_bipartite_graph(1 << 31, 1 << 30)),
        (
            "watts-strogatz",
            watts_strogatz_graph(1 << 31, 1 << 30, 0.1, 0),
        ),
        ("regular", random_regular_graph(1 << 30, 1 << 31, 0)),
        (
            "block model",
            stochastic_block_model(&[1 << 31], &[vec![1.0]], 0, false),
        ),
        ("geometric", random_geometric_graph(1 << 31, 0.5, 0)),
        ("geometric", random_geometric_graph(1 << 31, 9.0, 0)),
    ];
    for (what, result) in edges {
        assert_eq!(result.unwrap_err(), Error::Overflow("edge count"), "{what}");
    }
    assert_eq!(
        planted_partition_graph(big, 0, 0.5, 0.1, 0).unwrap_err(),
        Error::Overflow("number of blocks")
    );
    // Nodes counted in a degree sequence are bounded by its length; an empty clique family
    // returns at once however many cliques are asked for.
    assert_eq!(caveman_graph(big, 0).unwrap().node_count(), 0);
    assert_eq!(caveman_graph(0, big).unwrap().node_count(), 0);
    assert!(matches!(
        havel_hakimi_graph(&[big, big]),
        Err(Error::InvalidArgument(_))
    ));
    // Ordinary sizes still work, also where `r^(h + 1)` needs more than 32 bits.
    assert_eq!(balanced_tree(70_000, 1).unwrap().node_count(), 70_001);
    assert_eq!(balanced_tree(3, 4).unwrap().edge_count(), 3 + 9 + 27 + 81);
    let (tree, cube) = (binomial_tree(5).unwrap(), hypercube_graph(5).unwrap());
    assert_eq!((tree.node_count(), tree.edge_count()), (32, 31));
    assert_eq!((cube.node_count(), cube.edge_count()), (32, 80));
    assert_eq!(complete_bipartite_graph(2, 3).unwrap().edge_count(), 6);
    assert_eq!(star_graph(4).unwrap().node_count(), 5);
    assert_eq!(random_tournament(6, 1).unwrap().edge_count(), 15);
    assert_eq!(
        complete_multipartite_graph(&[1, 2, 3])
            .unwrap()
            .edge_count(),
        11
    );
    let sbm = stochastic_block_model(&[3, 2], &[vec![1.0, 1.0], vec![1.0, 0.0]], 0, false);
    assert_eq!(sbm.unwrap().edge_count(), 3 + 6);
    assert_eq!(grid_2d_graph(3, 4).unwrap().edge_count(), 17);
}

/// Zero sizes once bypassed the domain checks (`1 <= r <= n`, `d < n`) or returned a "tree"
/// without nodes.
#[test]
fn zero_sizes_respect_the_documented_domains() {
    let invalid =
        |result: Result<Snapshot, Error>| matches!(result, Err(Error::InvalidArgument(_)));
    assert!(invalid(turan_graph(0, 1)));
    assert!(invalid(turan_graph(0, 0)));
    assert!(invalid(random_regular_graph(2, 0, 0)));
    assert!(invalid(random_regular_graph(0, 0, 0)));
    assert!(invalid(random_labeled_tree(0, 0)));
    assert!(invalid(full_rary_tree(0, 3)));
    assert_eq!(turan_graph(1, 1).unwrap().node_count(), 1);
    assert_eq!(random_regular_graph(0, 1, 0).unwrap().node_count(), 1);
    assert_eq!(random_labeled_tree(1, 0).unwrap().node_count(), 1);
    let cube = hypercube_graph(0).unwrap();
    assert_eq!((cube.node_count(), cube.edge_count()), (1, 0));
    assert_eq!(full_rary_tree(0, 1).unwrap().node_count(), 1);
    assert_eq!(full_rary_tree(3, 0).unwrap().node_count(), 0);
}

/// A grid without columns once ran through all its rows, where nothing could stop it.
#[test]
fn grids_without_nodes_return_at_once() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (m, n) in [(usize::MAX, 0), (0, usize::MAX), (0, 0)] {
            let _ = tx.send(grid_2d_graph(m, n).unwrap().node_count());
        }
    });
    for _ in 0..3 {
        let limit = std::time::Duration::from_secs(600);
        assert_eq!(rx.recv_timeout(limit), Ok(0));
    }
}

/// The matrix of fewer than two blocks does not hold both probabilities.
#[test]
fn planted_partitions_check_both_probabilities() {
    for l in 0..3 {
        for bad in [-1.0, 2.0, f64::NAN] {
            for (p_in, p_out) in [(bad, 0.5), (0.5, bad)] {
                let result = planted_partition_graph(l, 1, p_in, p_out, 0);
                assert!(
                    matches!(result, Err(Error::InvalidArgument(_))),
                    "{l} blocks, {p_in}, {p_out}"
                );
            }
        }
        let s = planted_partition_graph(l, 1, 0.0, 1.0, 0).unwrap();
        assert_eq!((s.node_count(), s.edge_count()), (l, l / 2));
    }
}
