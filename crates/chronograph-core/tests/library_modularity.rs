//! The modularity family of the algorithm library: zero weights and invalid resolutions.

use std::sync::Arc;

use chronograph_core::algorithms::greedy_modularity_communities;
use chronograph_core::{Graph, Snapshot};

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
