//! Named regression tests that the deliberate mutation controls
//! (`scripts/mutation_controls.py`) must turn red. Each test pins one specific failure mode.

use chronograph_core::{
    Components, Conflict, ConnectivityOptions, Error, Graph, ShortestPaths, SsspOptions,
    UpdateMode, UpdatePolicy, connectivity, merge, sssp,
};

fn dynamic_paths(snapshot: &chronograph_core::Snapshot, root: &str) -> ShortestPaths {
    ShortestPaths::build_with(
        snapshot,
        root,
        SsspOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap()
}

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

/// A dynamic repair must invalidate the whole subtree below a closed tree arc, not only its
/// head: `c` sits two levels below the closure and must get the longer distance. The leaves
/// `e0..e4` keep the affected region below half of the labels (larger regions rebuild).
#[test]
fn closure_invalidates_the_whole_subtree() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c", "d", "e0", "e1", "e2", "e3", "e4"])
        .unwrap();
    g.add_edges((0..5).map(|i| ("s".to_string(), format!("e{i}"), 1)))
        .unwrap();
    g.add_edges([
        ("s", "a", 1),
        ("a", "b", 1),
        ("b", "c", 1),
        ("s", "d", 5),
        ("d", "c", 5),
    ])
    .unwrap();
    let base = g.commit("");
    let p = dynamic_paths(&base, "s");
    g.remove_edge("s", "a").unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(q.stats().invalidated_labels, 3);
    assert_eq!(
        [
            q.distance_to("a").unwrap(),
            q.distance_to("b").unwrap(),
            q.distance_to("c").unwrap()
        ],
        [None, None, Some(10)]
    );
}

/// Invalidated labels must restart from their incoming arcs: after the closure `b` is reachable
/// only through the existing (unchanged) arc `x -> b`.
#[test]
fn invalidated_labels_restart_from_incoming_arcs() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "x"]).unwrap();
    g.add_edges([("s", "a", 1), ("a", "b", 1), ("s", "x", 1), ("x", "b", 4)])
        .unwrap();
    let base = g.commit("");
    let p = dynamic_paths(&base, "s");
    g.set_weight("a", "b", 9).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(q.distance_to("b").unwrap(), Some(5));
    assert_eq!(
        q.path_to("b")
            .unwrap()
            .unwrap()
            .iter()
            .map(|s| &**s)
            .collect::<Vec<_>>(),
        ["s", "x", "b"]
    );
}

/// Switching a large update to the dense working array must keep every label it did not touch:
/// improving a 5,000-node chain densifies, and the separate branch `t` keeps its distance.
#[test]
fn dense_switch_keeps_untouched_labels() {
    let mut g = Graph::directed();
    let chain: Vec<String> = (0..5_000).map(|i| format!("c{i:05}")).collect();
    g.add_nodes(["s", "t"]).unwrap();
    g.add_nodes(chain.iter().map(String::as_str)).unwrap();
    g.add_edge("s", "t", 3).unwrap();
    g.add_edge("s", &chain[0], 10).unwrap();
    g.add_edges(chain.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    g.set_weight("s", &chain[0], 1).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert!(q.stats().densified);
    assert_eq!(q.distance_to("t").unwrap(), Some(3));
    assert_eq!(q.distance_to(&chain[4_999]).unwrap(), Some(1 + 4_999));
}

/// The dynamic connectivity policy may skip a rebuild only after finding another connection.
#[test]
fn dynamic_connectivity_detects_a_disconnecting_removal() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("c", "d", 1)])
        .unwrap();
    let base = g.commit("");
    let c = Components::build_with(
        &base,
        ConnectivityOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap();
    let mut redundant = base.branch();
    redundant.remove_edge("a", "b").unwrap();
    let r = c.at(&redundant.commit("")).unwrap();
    assert_eq!(
        (r.mode(), r.component_count()),
        (UpdateMode::Incremental, 1)
    );
    g.remove_edge("c", "d").unwrap();
    let d = c.at(&g.commit("")).unwrap();
    assert_eq!(d.mode(), UpdateMode::Rebuild);
    assert!(!d.connected("a", "d").unwrap());
    assert_eq!(d.component_count(), 2);
}

/// A merge whose other side removed a node must not silently drop edges this side added to it.
#[test]
fn merge_detects_edges_left_dangling_by_a_removed_node() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "d"]).unwrap();
    let base = g.commit("base");
    let mut ours = base.branch();
    ours.add_edge("d", "a", 1).unwrap();
    let mut theirs = base.branch();
    theirs.remove_node("d").unwrap();
    let err = merge(&ours.commit("o"), &theirs.commit("t"), "").unwrap_err();
    assert_eq!(
        err,
        Error::MergeConflict(vec![Conflict::NodeInUse {
            node: "d".into(),
            edges: vec![("d".into(), "a".into())],
        }])
    );
}

/// A change both sides made identically is already applied, not a conflict.
#[test]
fn merge_accepts_changes_already_present() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("base");
    let (mut ours, mut theirs) = (base.branch(), base.branch());
    ours.set_weight("a", "b", 7).unwrap();
    theirs.set_weight("b", "a", 7).unwrap();
    let merged = merge(&ours.commit("o"), &theirs.commit("t"), "").unwrap();
    assert_eq!(merged.weight("a", "b").unwrap(), 7);
}
