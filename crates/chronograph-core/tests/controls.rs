//! Named regression tests that the deliberate mutation controls
//! (`scripts/mutation_controls.py`) must turn red. Each test pins one specific failure mode.

use chronograph_core::{Graph, UpdateMode, connectivity, sssp};

/// Undirected insertions must seed both orientations: here the new edge's stored key starts
/// at `x`, which is unreachable, so only the reverse orientation `y → x` can improve anything.
#[test]
fn undirected_insertion_seeds_both_orientations() {
    let mut g = Graph::undirected();
    g.add_nodes(["s", "x", "y"]).unwrap(); // interned in this order: s < x < y
    g.add_edge("s", "y", 1).unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    assert_eq!(p.distance_to("x").unwrap(), None);
    g.add_edge("x", "y", 1).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(q.distance_to("x").unwrap(), Some(2));
    assert_eq!(q.path_to("x").unwrap().unwrap().len(), 3);
}

/// A weight decrease on a tree arc must propagate to every vertex below it.
#[test]
fn weight_decrease_propagates_to_descendants() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c"]).unwrap();
    g.add_edges([("s", "a", 10), ("a", "b", 1), ("b", "c", 1)])
        .unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    g.set_weight("s", "a", 2).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(
        [
            q.distance_to("a").unwrap(),
            q.distance_to("b").unwrap(),
            q.distance_to("c").unwrap()
        ],
        [Some(2), Some(3), Some(4)]
    );
    assert_eq!(q.stats().changed_labels, 3);
}

/// An edge deletion must be reported as a rebuild (and produce correct distances).
#[test]
fn deletion_is_reported_as_rebuild() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b"]).unwrap();
    g.add_edges([("s", "a", 1), ("a", "b", 1), ("s", "b", 5)])
        .unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    g.remove_edge("a", "b").unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Rebuild);
    assert!(q.stats().reason.is_some());
    assert_eq!(q.distance_to("b").unwrap(), Some(5));
}

/// Sibling versions at the same depth must never share results.
#[test]
fn sibling_results_are_independent() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "t"]).unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    let mut left = base.branch();
    left.add_edge("s", "t", 1).unwrap();
    let mut right = base.branch();
    right.add_edge("s", "t", 7).unwrap();
    let (l, r) = (left.commit("l"), right.commit("r"));
    let pl = p.at(&l).unwrap();
    let pr = p.at(&r).unwrap();
    assert_eq!(
        (pl.distance_to("t").unwrap(), pr.distance_to("t").unwrap()),
        (Some(1), Some(7))
    );
    assert_eq!(pr.version_id(), r.version_id());
}

/// After an edge deletion the connectivity index must not keep the stale union.
#[test]
fn edge_deletion_rebuilds_components() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let base = g.commit("");
    let c = connectivity(&base).unwrap();
    assert!(c.connected("a", "c").unwrap());
    g.remove_edge("b", "c").unwrap();
    let d = c.at(&g.commit("")).unwrap();
    assert_eq!(d.mode(), UpdateMode::Rebuild);
    assert!(!d.connected("a", "c").unwrap());
    assert_eq!(d.component_count(), 2);
}
