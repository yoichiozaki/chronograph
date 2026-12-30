//! The modularity family of the algorithm library: zero weights and invalid resolutions.

use std::sync::Arc;

use chronograph_core::algorithms::{
    greedy_modularity_communities, leiden_communities, leiden_communities_with_max_moves,
    louvain_communities, louvain_communities_with_max_moves, modularity,
};
use chronograph_core::{Error, Graph, Snapshot};

fn undirected(nodes: &[&str], edges: &[(&str, &str, u64)]) -> Snapshot {
    let mut g = Graph::undirected();
    g.add_nodes(nodes.iter().copied()).unwrap();
    g.add_edges(edges.iter().copied()).unwrap();
    g.commit("input")
}

fn groups(list: &[&[&str]]) -> Vec<Vec<Arc<str>>> {
    list.iter()
        .map(|g| g.iter().map(|&v| Arc::from(v)).collect())
        .collect()
}

/// With every weight 0 there is no modularity signal: the documented singletons, also for
/// `best_n = 1`, whose shortcut once united everything first.
#[test]
fn zero_weights_give_singletons_whatever_best_n() {
    let zero = undirected(&["a", "b", "c"], &[("a", "b", 0), ("b", "c", 0)]);
    for best_n in [None, Some(1), Some(2), Some(3)] {
        let got = greedy_modularity_communities(&zero, 1.0, 1, best_n, true).unwrap();
        assert_eq!(got, groups(&[&["a"], &["b"], &["c"]]), "best_n {best_n:?}");
    }
    // Hop counts still see the edges, and positive weights still honor best_n = 1.
    let all = groups(&[&["a", "b", "c"]]);
    assert_eq!(
        greedy_modularity_communities(&zero, 1.0, 1, Some(1), false).unwrap(),
        all
    );
    let one = undirected(&["a", "b", "c"], &[("a", "b", 1), ("b", "c", 1)]);
    assert_eq!(
        greedy_modularity_communities(&one, 1.0, 1, Some(1), true).unwrap(),
        all
    );
}

fn invalid<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::InvalidArgument(_)))
}

/// NaN or infinite resolutions leave every gain undefined; they once returned singletons as if
/// they were a genuine optimum.
#[test]
fn non_finite_resolutions_are_rejected() {
    let path = undirected(&["0", "1", "2"], &[("0", "1", 1), ("1", "2", 1)]);
    let lonely = undirected(&["0", "1"], &[]);
    for s in [&path, &lonely] {
        let nodes = s.nodes();
        let all: Vec<&str> = nodes.iter().map(|v| &**v).collect();
        for r in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                invalid(louvain_communities(s, r, 1e-7, 0, false)),
                "louvain {r}"
            );
            assert!(
                invalid(greedy_modularity_communities(s, r, 1, None, true)),
                "greedy {r}"
            );
            assert!(invalid(greedy_modularity_communities(
                s,
                r,
                1,
                Some(1),
                true
            )));
            assert!(invalid(leiden_communities(
                s,
                r,
                "modularity",
                0.01,
                None,
                0,
                false
            )));
            assert!(
                invalid(modularity(s, std::slice::from_ref(&all), r, false)),
                "modularity {r}"
            );
            assert!(
                invalid(louvain_communities(s, 1.0, r, 0, false)),
                "threshold {r}"
            );
        }
    }
    // Finite values, negative ones included as in NetworkX, still work.
    for r in [0.0, 0.5, 2.0, -1.0] {
        assert!(louvain_communities(&path, r, 1e-7, 0, false).is_ok());
        assert!(greedy_modularity_communities(&path, r, 1, None, false).is_ok());
        assert!(modularity(&path, &[vec!["0", "1", "2"]], r, false).is_ok());
    }
}

/// The score of one community is `1 - resolution` for every graph with weight. The resolution once
/// multiplied the raw degrees first, which overflowed to infinity, or to NaN where a community has
/// weight in one direction only.
#[test]
fn large_resolutions_and_weights_give_finite_scores() {
    for directed in [false, true] {
        for weight in [1, u64::MAX] {
            let mut g = Graph::new(directed);
            g.add_nodes(["a", "b", "c"]).unwrap();
            g.add_edges([("a", "b", weight), ("c", "b", weight)])
                .unwrap();
            let s = g.commit("stars");
            for gamma in [1.0, 1e200, 1e260, 1e280, 1e308, f64::MAX, -1e280, -f64::MAX] {
                let one = modularity(&s, &[vec!["a", "b", "c"]], gamma, true).unwrap();
                assert_eq!(one, 1.0 - gamma);
                // Undirected, the shares of the degrees are 1/2 and 1/2; directed, no community
                // has weight both out and in.
                let sides = modularity(&s, &[vec!["a", "c"], vec!["b"]], gamma, true).unwrap();
                assert_eq!(sides, if directed { 0.0 } else { -0.5 * gamma });
                // Joining b adds 1/2 - gamma/4 to the score of a or c, or 1/2 - gamma/2 directed.
                let found = louvain_communities(&s, gamma, 1e-7, 0, true).unwrap();
                let want: &[&[&str]] = if gamma >= if directed { 1.0 } else { 2.0 } {
                    &[&["a"], &["b"], &["c"]]
                } else {
                    &[&["a", "b", "c"]]
                };
                assert_eq!(found, groups(want), "{directed} {weight} {gamma}");
            }
        }
    }
}

/// Moves whose gains are equal undid each other for ever, because rounding made each look better than
/// the other.
#[test]
fn moves_that_are_equally_good_come_to_an_end() {
    type Edge = (usize, usize, u64);
    let graph = |directed: bool, edges: &[Edge]| {
        let mut g = Graph::new(directed);
        let name = |v: usize| format!("n{v}");
        let ends = edges.iter().flat_map(|&(a, b, _)| [a, b]);
        let nodes: std::collections::BTreeSet<String> = ends.map(name).collect();
        g.add_nodes(nodes.iter()).unwrap();
        g.add_edges(edges.iter().map(|&(a, b, w)| (name(a), name(b), w)))
            .unwrap();
        g.commit("ties")
    };
    let pairs = [
        (0, 5),
        (0, 6),
        (0, 7),
        (1, 6),
        (1, 7),
        (2, 5),
        (2, 6),
        (3, 5),
        (3, 6),
        (5, 6),
    ];
    let ones = graph(false, &pairs.map(|(a, b)| (a, b, 1)));
    let want = groups(&[&["n0", "n1", "n7"], &["n2", "n3", "n5", "n6"]]);
    for seed in 0..50 {
        let found = louvain_communities_with_max_moves(&ones, 1.0, 1e-7, seed, false, Some(1000));
        assert_eq!(found.unwrap(), want, "seed {seed}");
    }
    // Products of such weights are rounded, so exact ties cannot be seen as ties.
    let x = (1u64 << 60) / 3;
    let heavy = [
        (0, 2, x),
        (0, 4, x),
        (1, 3, 4 * x),
        (1, 4, 3 * x),
        (2, 3, 3 * x),
    ];
    let heavy = graph(false, &heavy);
    let arcs = [
        (2, 1, 4),
        (2, 5, 4),
        (3, 0, 3),
        (3, 6, 1),
        (4, 2, 2),
        (4, 3, 1),
        (4, 6, 2),
        (5, 4, 3),
        (6, 0, 4),
        (6, 4, 2),
    ];
    let arcs = graph(true, &arcs.map(|(a, b, w)| (a, b, w * x)));
    for s in [&heavy, &arcs] {
        for seed in 0..50 {
            louvain_communities_with_max_moves(s, 1.0, 1e-7, seed, true, Some(1000)).unwrap();
        }
    }
    let (a, b) = (u64::MAX >> 1, (1 << 53) + 1);
    let mixed = [
        (0, 2, a),
        (0, 6, b),
        (1, 2, b),
        (1, 3, 1),
        (1, 7, 1),
        (2, 4, b),
        (2, 7, 1),
        (3, 7, b),
        (4, 6, 1),
        (4, 7, b),
        (4, 8, b),
        (5, 7, b),
        (5, 8, 1),
        (6, 8, a),
    ];
    let mixed = graph(false, &mixed);
    for seed in 0..50 {
        let third = 1.0 / 3.0;
        leiden_communities_with_max_moves(&mixed, third, "cpm", 0.01, None, seed, true, Some(1000))
            .unwrap();
    }
}
