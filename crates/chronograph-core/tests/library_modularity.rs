//! The modularity family of the algorithm library: zero weights and invalid resolutions.

use std::sync::Arc;

use chronograph_core::algorithms::{
    greedy_modularity_communities, leiden_communities, louvain_communities, modularity,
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
