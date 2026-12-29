//! Named regression tests that the deliberate mutation controls
//! (`scripts/mutation_controls.py`) must turn red. Each test pins one specific failure mode.

use chronograph_core::{
    Components, Conflict, ConnectivityOptions, CoreNumbers, Error, Graph, GraphDiff, MaxFlow,
    Repository, ShortestPaths, SsspOptions, StrongComponents, Triangles, UpdateMode, UpdatePolicy,
    connectivity, merge, sssp,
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

/// An update that switches to the dense working array in the middle of its propagation hands
/// the pending queue to the build's loop: a cheaper first arc improves all 1,000 labels of a
/// chain, the switch happens at the 256th write, and the far end must still improve.
#[test]
fn dense_switch_continues_the_pending_propagation() {
    let mut g = Graph::directed();
    let chain: Vec<String> = (0..1_000).map(|i| format!("c{i:04}")).collect();
    g.add_node("s").unwrap();
    g.add_nodes(chain.iter().map(String::as_str)).unwrap();
    g.add_edge("s", &chain[0], 10).unwrap();
    g.add_edges(chain.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    g.set_weight("s", &chain[0], 1).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    let s = q.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert!(s.densified, "{s:?}");
    assert_eq!(s.changed_labels, 1_000);
    assert_eq!(q.distance_to(&chain[999]).unwrap(), Some(1 + 999));
    assert_eq!(p.diff(&q).unwrap().len(), 1_000);
}

/// The switch to the dense array counts label writes, not distinct labels: below the new free
/// arc each label improves twice (first through a jump arc, then along the chain), so 200
/// changed labels take 398 writes and the update switches after 256 of them.
#[test]
fn dense_switch_counts_repeated_writes() {
    let mut g = Graph::directed();
    let chain: Vec<String> = (0..300).map(|i| format!("c{i:03}")).collect();
    g.add_node("s").unwrap();
    g.add_nodes(chain.iter().map(String::as_str)).unwrap();
    g.add_edge("s", &chain[0], 10).unwrap();
    g.add_edges(chain.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    g.add_edges(chain.windows(3).map(|w| (w[0].as_str(), w[2].as_str(), 3)))
        .unwrap();
    let base = g.commit("");
    let p = sssp(&base, "s").unwrap();
    g.add_edge("s", &chain[100], 0).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    let s = q.stats();
    assert_eq!((s.changed_labels, s.successful_relaxations), (200, 398));
    assert!(s.densified, "{s:?}");
    assert_eq!(q.distance_to(&chain[299]).unwrap(), Some(199));
}

#[test]
fn sparse_repair_shares_a_restored_label_leaf() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a"]).unwrap();
    // Reserve the rest of the first leaf on a sibling so b has its own leaf.
    let mut sibling = g.commit("").branch();
    for i in 0..30 {
        sibling.add_node(&i.to_string()).unwrap();
    }
    g.add_node("b").unwrap();
    g.add_edges([("s", "a", 2), ("a", "b", 1)]).unwrap();
    let p = dynamic_paths(&g.commit(""), "s");
    g.set_weight("s", "a", 1).unwrap();
    g.set_weight("a", "b", 2).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert!(!q.stats().densified);
    assert_eq!(q.distance_to("a").unwrap(), Some(1));
    assert_eq!(q.distance_to("b").unwrap(), Some(3));
    assert_eq!(q.tree(), p.tree());
    let sharing = q.label_sharing(&p);
    assert_eq!((sharing.leaves, sharing.shared_leaves), (2, 1));
}

/// A densified dynamic repair reports every invalidated label as changed, also those restored
/// exactly: `a` keeps its distance through `y`, so the 300 chain labels below it get their old
/// labels back. 301 invalidations exceed the 256-write switch; the 400 leaves keep the region
/// below half of the labels. Restored labels keep their label blocks shared.
#[test]
fn densified_update_counts_labels_restored_unchanged() {
    let mut g = Graph::directed();
    let chain: Vec<String> = (0..300).map(|i| format!("c{i:03}")).collect();
    let leaves: Vec<String> = (0..400).map(|i| format!("l{i:03}")).collect();
    g.add_nodes(["s", "a", "y"]).unwrap();
    g.add_nodes(chain.iter().chain(&leaves).map(String::as_str))
        .unwrap();
    g.add_edges([("s", "a", 1), ("s", "y", 0), ("y", "a", 1)])
        .unwrap();
    g.add_edge("a", &chain[0], 1).unwrap();
    g.add_edges(chain.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    g.add_edges(leaves.iter().map(|l| ("s", l.as_str(), 1)))
        .unwrap();
    let base = g.commit("");
    let p = dynamic_paths(&base, "s");
    assert_eq!(p.path_to("a").unwrap().unwrap().len(), 2, "a hangs below s");
    g.set_weight("s", "a", 5).unwrap();
    let q = p.at(&g.commit("")).unwrap();
    let s = q.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert!(s.densified, "{s:?}");
    assert_eq!((s.invalidated_labels, s.changed_labels), (301, 301));
    assert_eq!(
        q.path_to("a")
            .unwrap()
            .unwrap()
            .iter()
            .map(|s| &**s)
            .collect::<Vec<_>>(),
        ["s", "y", "a"]
    );
    assert_eq!(q.distance_to(&chain[299]).unwrap(), Some(1 + 300));
    assert!(p.diff(&q).unwrap().is_empty(), "no distance changed");
    let sharing = q.label_sharing(&p);
    assert_eq!(sharing.leaves - sharing.shared_leaves, 1, "{sharing:?}");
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

/// Reverting a commit that a merge brought in undoes that commit's own changes, against its own
/// parent: the merged branch's earlier commit stays, and so do the merging side's changes.
#[test]
fn revert_undoes_a_merged_commit_against_its_own_parent() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "m"]).unwrap();
    let base = g.commit("base");
    let mut side = base.branch();
    side.add_edge("a", "b", 1).unwrap();
    let first = side.commit("first");
    side.add_edge("b", "c", 2).unwrap();
    let second = side.commit("second");
    let mut main = base.branch();
    main.add_edge("m", "a", 3).unwrap();
    let merged = merge(&main.commit("main"), &second, "merge").unwrap();
    let undone = chronograph_core::revert(&merged, second.version_id(), "undo second").unwrap();
    let mut expected = merged.branch();
    expected
        .apply_diff(&chronograph_core::diff(&second, &first).unwrap())
        .unwrap();
    assert_eq!(
        undone.content_digest(),
        expected.commit("expected").content_digest()
    );
    assert!(undone.has_edge("a", "b") && undone.has_edge("m", "a") && !undone.has_edge("b", "c"));
}

/// An arc that closes a cycle must merge every component on the cycle.
#[test]
fn strong_components_merge_on_cycle_closing_insertions() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("c", "a", 1).unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.component_count(), 1);
    assert!(next.strongly_connected("a", "c").unwrap() && !next.is_acyclic());
}

/// Removing an arc of a cycle without another path must split the component.
#[test]
fn strong_components_split_when_a_cycle_is_cut() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "x", "y", "z", "w"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])
        .unwrap();
    let index = StrongComponents::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("b", "c").unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.component_count(), 7);
    assert!(next.is_acyclic());
}

/// A certificate repair may only take a parent with a lower level: once b -> c is removed, c's
/// other predecessor d is its own child in the out-tree, and {a, b} no longer reaches {c, d}.
#[test]
fn strong_component_certificates_need_a_lower_parent() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d", "x", "y", "z", "w"])
        .unwrap();
    g.add_edges([
        ("a", "b", 1),
        ("b", "a", 1),
        ("b", "c", 1),
        ("c", "a", 1),
        ("c", "d", 1),
        ("d", "c", 1),
    ])
    .unwrap();
    let index = StrongComponents::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("b", "c").unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.component_count(), 6);
    assert!(
        next.strongly_connected("c", "d").unwrap() && next.strongly_connected("a", "b").unwrap()
    );
    assert!(!next.strongly_connected("a", "c").unwrap());
}

/// An inserted arc between two components must enter their boundary lists: the cycle closed in
/// the next version runs through it.
#[test]
fn strong_component_boundary_lists_record_inserted_arcs() {
    let mut g = Graph::directed();
    g.add_nodes(["a1", "a2", "a3", "b1", "b2", "b3"]).unwrap();
    g.add_edges([
        ("a1", "a2", 1),
        ("a2", "a3", 1),
        ("a3", "a1", 1),
        ("b1", "b2", 1),
        ("b2", "b3", 1),
        ("b3", "b1", 1),
    ])
    .unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("a2", "b2", 1).unwrap();
    let one_way = index.at(&g.commit("a to b")).unwrap();
    g.add_edge("b3", "a3", 1).unwrap();
    let both = one_way.at(&g.commit("b to a")).unwrap();
    assert_eq!(both.mode(), UpdateMode::Incremental);
    assert_eq!(both.component_count(), 1);
    assert!(both.strongly_connected("a1", "b1").unwrap());
}

/// A back arc out of a component that no arc enters (a source) moves it below the arc's target,
/// and one into a component that no arc leaves (a sink) moves it above the arc's origin, without
/// a search; an arc whose ends have other neighbors may close a cycle and is searched.
#[test]
fn only_sources_and_sinks_move_without_a_search() {
    // The build orders y < x < w, and nothing enters x.
    let mut g = Graph::directed();
    g.add_nodes(["x", "w", "y"]).unwrap();
    g.add_edge("x", "w", 1).unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let moved = index.at(&g.commit("source")).unwrap();
    let s = moved.stats();
    assert_eq!((s.searched_insertions, s.relabelled_components), (1, 2));
    assert!(moved.reaches("x", "y").unwrap());
    assert!(moved.reaches("x", "w").unwrap());
    // The build orders c < d < a < b; something enters b, nothing leaves d.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("c", "d", 1)]).unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("b", "d", 1).unwrap();
    let moved = index.at(&g.commit("sink")).unwrap();
    let s = moved.stats();
    assert_eq!((s.searched_insertions, s.relabelled_components), (1, 1));
    assert!(moved.reaches("b", "d").unwrap());
    assert!(moved.reaches("a", "d").unwrap());
    assert!(moved.reaches("c", "d").unwrap());
    // y -> p -> x: the arc x -> y closes a cycle.
    let mut g = Graph::directed();
    g.add_nodes(["y", "p", "x"]).unwrap();
    g.add_edges([("y", "p", 1), ("p", "x", 1)]).unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let cycle = index.at(&g.commit("cycle")).unwrap();
    assert_eq!(cycle.mode(), UpdateMode::Incremental);
    assert_eq!(cycle.component_count(), 1);
}

/// A triangle whose three edges arrive in one commit is counted once.
#[test]
fn triangle_formed_in_one_commit_counts_once() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let index = Triangles::build(&g.commit("")).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        .unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(
        (next.triangle_count(), next.triangles("a").unwrap()),
        (1, 1)
    );
}

/// Candidates for a higher core number without enough support must be evicted: the graph
/// stays a forest, so every core number stays 1.
#[test]
fn core_insertion_evicts_unsupported_candidates() {
    let mut g = Graph::undirected();
    g.add_nodes(["u", "v", "w", "x", "y"]).unwrap();
    g.add_edges([("u", "x", 1), ("x", "y", 1), ("v", "w", 1)])
        .unwrap();
    let index = CoreNumbers::build(&g.commit("")).unwrap();
    g.add_edge("u", "v", 1).unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.degeneracy(), 1);
    assert_eq!(next.stats().promoted, 0);
}

/// Lowering a capacity below the flow it carries must cut the flow back.
#[test]
fn flow_repairs_flow_above_a_lowered_capacity() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "t"]).unwrap();
    g.add_edges([("s", "a", 5), ("a", "t", 5)]).unwrap();
    let index = MaxFlow::build_with(&g.commit(""), "s", "t", UpdatePolicy::Dynamic).unwrap();
    g.set_weight("s", "a", 2).unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.value(), 2);
    assert_eq!(next.cut_edges(), vec![("s".into(), "a".into(), 2)]);
}

/// Dinic must keep running phases until no augmenting path is left, whatever its length.
#[test]
fn max_flow_uses_augmenting_paths_of_every_length() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c", "t"]).unwrap();
    g.add_edges([
        ("s", "a", 1),
        ("a", "t", 1),
        ("s", "b", 1),
        ("b", "c", 1),
        ("c", "t", 1),
    ])
    .unwrap();
    assert_eq!(MaxFlow::build(&g.commit(""), "s", "t").unwrap().value(), 2);
}

/// Edges of equal weight are ordered by their smaller endpoint ID first: a-d (5) comes before
/// b-c (5) and replaces it on the cycle a-b-c-d.
#[test]
fn spanning_forest_ties_follow_the_id_order() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 5), ("c", "d", 1)])
        .unwrap();
    let index = chronograph_core::SpanningForest::build(&g.commit("")).unwrap();
    g.add_edge("a", "d", 5).unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert!(next.in_forest("a", "d").unwrap() && !next.in_forest("b", "c").unwrap());
    assert_eq!(
        next.edges(),
        chronograph_core::minimum_spanning_forest(next.snapshot()).unwrap()
    );
}

/// A removed forest edge is replaced by the lightest edge crossing the cut, not the first one
/// read: s reads s-a (9) before s-b (2).
#[test]
fn spanning_forest_cut_takes_the_lightest_crossing_edge() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "s", "t"]).unwrap();
    g.add_edges([
        ("s", "t", 1),
        ("t", "a", 1),
        ("t", "b", 1),
        ("s", "a", 9),
        ("s", "b", 2),
    ])
    .unwrap();
    let index =
        chronograph_core::SpanningForest::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("s", "t").unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.stats().reconnected_edges, 1);
    assert_eq!(
        next.edges(),
        chronograph_core::minimum_spanning_forest(next.snapshot()).unwrap()
    );
    assert!(next.in_forest("s", "b").unwrap());
}

/// An inserted arc moves every affected node under the nearest common ancestor `c`, down to the
/// nodes two levels below `c`: here `r -> y` gives `b` (depth 2, reached from `y`) the immediate
/// dominator `r` instead of `a`.
#[test]
fn dominator_insertion_moves_nodes_two_levels_below_the_common_ancestor() {
    let mut g = Graph::directed();
    g.add_nodes(["r", "a", "y", "b"]).unwrap();
    g.add_edges([("r", "a", 1), ("a", "y", 1), ("a", "b", 1), ("y", "b", 1)])
        .unwrap();
    let index = chronograph_core::Dominators::build(&g.commit(""), "r").unwrap();
    assert_eq!(index.idom("b").unwrap().as_deref(), Some("a"));
    g.add_edge("r", "y", 1).unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.idom("y").unwrap().as_deref(), Some("r"));
    assert_eq!(next.idom("b").unwrap().as_deref(), Some("r"));
}

/// A flow of value 0 has nothing to continue from: once the source reaches the sink the update
/// is a solve from zero and must say so, whatever else the commit removes or lowers.
#[test]
fn a_zero_flow_reaching_the_sink_reports_a_rebuild() {
    for directed in [true, false] {
        for also in ["nothing", "node", "edge", "capacity"] {
            let mut g = Graph::new(directed);
            g.add_nodes(["s", "a", "b", "t", "x", "y", "z"]).unwrap();
            g.add_edges([("s", "a", 2), ("b", "t", 3), ("x", "y", 4)])
                .unwrap();
            let policy = UpdatePolicy::Dynamic;
            let index = MaxFlow::build_with(&g.commit("apart"), "s", "t", policy).unwrap();
            g.add_edge("a", "b", 1).unwrap();
            match also {
                "node" => g.remove_node("z").unwrap(),
                "edge" => g.remove_edge("x", "y").unwrap(),
                "capacity" => g.set_weight("x", "y", 1).unwrap(),
                _ => {}
            }
            let target = g.commit("bridge");
            let next = index.at(&target).unwrap();
            let ctx = format!("directed {directed}, {also}");
            assert_eq!(
                (next.mode(), next.value()),
                (UpdateMode::Rebuild, 1),
                "{ctx}"
            );
            let reason = next.stats().reason.as_deref().unwrap();
            assert!(
                reason.starts_with("the previous flow was 0 and the source now reaches the sink"),
                "{ctx}: {reason}"
            );
            let fresh = MaxFlow::build(&target, "s", "t").unwrap();
            assert_eq!(next.source_side(), fresh.source_side(), "{ctx}");
            assert_eq!(next.cut_edges(), fresh.cut_edges(), "{ctx}");
        }
    }
}

/// The content digest covers weights.
#[test]
fn content_digest_covers_weights() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let before = g.commit("").content_digest();
    g.set_weight("a", "b", 2).unwrap();
    assert_ne!(g.commit("").content_digest(), before);
}

/// Composing change sets checks that the second starts where the first ends.
#[test]
fn composition_rejects_mismatched_boundaries() {
    let add = GraphDiff {
        added_nodes: vec!["a".into()],
        ..Default::default()
    };
    assert!(matches!(
        add.then(&add, true),
        Err(Error::IncompatibleDiffs(_))
    ));
}

/// The content digest covers attributes.
#[test]
fn content_digest_covers_attributes() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let before = g.commit("").content_digest();
    g.set_node_attr("a", "k", 1).unwrap();
    assert_ne!(g.commit("").content_digest(), before);
}

/// Rebuilding an ancestor restores the attribute values it had.
#[test]
fn ancestors_restore_attributes() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    g.set_node_attr("a", "k", 1).unwrap();
    let v1 = g.commit("one");
    g.set_node_attr("a", "k", 2).unwrap();
    let v2 = g.commit("two");
    let back = v2.ancestor(v1.version_id()).unwrap();
    assert_eq!(back.node_attr("a", "k").unwrap(), Some(1.into()));
}

/// Commit timestamps never decrease along history.
#[test]
fn timestamps_cannot_decrease() {
    let mut g = Graph::directed();
    g.commit_at("later", 10).unwrap();
    assert!(matches!(
        g.commit_at("earlier", 9),
        Err(Error::InvalidArgument(_))
    ));
}

/// A cost attribute on an undirected edge applies in both directions.
#[test]
fn undirected_costs_apply_in_both_directions() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 9).unwrap();
    g.set_edge_attr("a", "b", "cost", 0.5).unwrap();
    let s = g.commit("");
    let length = chronograph_core::algorithms::dijkstra_path_length(&s, "b", "a", "cost");
    assert_eq!(length.unwrap(), Some(0.5));
}

/// Instantaneous contacts chain at one instant even when the later hop sorts first (`a → b`
/// comes before `z → a` in ID order).
#[test]
fn instantaneous_contacts_chain_at_one_instant() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "z"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.add_edge("z", "a", 1).unwrap();
    g.set_edge_attr("a", "b", "time", 5).unwrap();
    g.set_edge_attr("z", "a", "time", 5).unwrap();
    let s = g.commit("");
    let arrival = chronograph_core::algorithms::earliest_arrival_times(
        &s,
        "z",
        &0.into(),
        None,
        "time",
        "duration",
    )
    .unwrap();
    assert_eq!(arrival.get("b"), Some(&5.into()));
}

/// A fresh repository directory under the system temporary directory, removed on drop.
struct RepoDir(std::path::PathBuf);

impl RepoDir {
    fn new(tag: &str) -> RepoDir {
        let dir =
            std::env::temp_dir().join(format!("chronograph-control-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        RepoDir(dir)
    }
}

impl Drop for RepoDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A ref update must compare the ref with the expected commit under its lock.
#[test]
fn ref_updates_compare_and_swap() {
    let dir = RepoDir::new("cas");
    let repo = Repository::init(&dir.0).unwrap();
    let mut g = Graph::directed();
    let first = g.commit("first");
    let second = g.commit("second");
    let (a, b) = (repo.store(&first).unwrap(), repo.store(&second).unwrap());
    repo.update_ref("main", Some(a), None).unwrap();
    let stale = repo.update_ref("main", Some(b), Some(b));
    assert!(matches!(stale, Err(Error::RefConflict { .. })), "{stale:?}");
    let missing = repo.update_ref("main", Some(b), None);
    assert!(
        matches!(missing, Err(Error::RefConflict { .. })),
        "{missing:?}"
    );
    assert_eq!(repo.get_ref("main").unwrap(), Some(a));
}

fn counter(s: &chronograph_core::Snapshot) -> i64 {
    match s.node_attr("counter", "value").unwrap() {
        Some(chronograph_core::Value::Int(n)) => n,
        _ => 0,
    }
}

/// A serializable update must re-run its function when another writer moved the ref after the
/// function read the tip (here: deterministically, from inside the function).
#[test]
fn update_reruns_after_a_concurrent_write() {
    let dir = RepoDir::new("update");
    let repo = Repository::init(&dir.0).unwrap();
    let mut g = Graph::directed();
    g.add_node("counter").unwrap();
    repo.publish("c", &g.commit("start"), None).unwrap();
    let other = Repository::open(&dir.0).unwrap();
    let mut calls = 0;
    let out = repo
        .update("c", |tip| {
            calls += 1;
            let tip = tip.expect("the ref exists");
            if calls == 1 {
                let theirs = other.checkout("c")?;
                let mut w = theirs.branch();
                w.set_node_attr("counter", "value", counter(&theirs) + 1)?;
                other.publish("c", &w.commit("concurrent"), Some(theirs.commit_id()))?;
            }
            let mut w = tip.branch();
            w.set_node_attr("counter", "value", counter(tip) + 1)?;
            Ok::<_, Error>(w.commit("mine"))
        })
        .unwrap();
    assert_eq!(calls, 2);
    assert_eq!(counter(&out), 2);
    assert_eq!(counter(&repo.checkout("c").unwrap()), 2);
}

/// A multigraph's projected edge has the smallest parallel weight, also when a batch lowers it
/// and when the cheapest parallel edge changes or goes.
#[test]
fn projection_is_the_cheapest_parallel_edge() {
    let none = Vec::<(&str, chronograph_core::Value)>::new;
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", None, 7, none()).unwrap();
    assert_eq!(g.commit("").weight("a", "b").unwrap(), 7);
    g.add_parallel_edges([
        ("a", "b", Some("4"), 4, none()),
        ("a", "b", Some("2"), 2, none()),
        ("a", "b", Some("9"), 9, none()),
    ])
    .unwrap();
    assert_eq!(g.commit("").weight("a", "b").unwrap(), 2);
    g.set_parallel_edge("a", "b", "2", 8, none()).unwrap();
    assert_eq!(g.commit("").weight("a", "b").unwrap(), 4);
    g.remove_parallel_edge("a", "b", "4").unwrap();
    assert_eq!(g.commit("").weight("a", "b").unwrap(), 7);
}

/// Merging multigraph branches applies parallel edges as records and recomputes the projection:
/// two new parallel edges with different weights on the two sides merge without conflict.
#[test]
fn multigraph_merges_recompute_the_projection() {
    let none = Vec::<(&str, chronograph_core::Value)>::new;
    let mut g = Graph::new_multi(false);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", Some("base"), 9, none())
        .unwrap();
    let base = g.commit("base");
    let mut ours = base.branch();
    ours.add_parallel_edge("a", "b", Some("ours"), 5, none())
        .unwrap();
    let mut theirs = base.branch();
    theirs
        .add_parallel_edge("a", "b", Some("theirs"), 3, none())
        .unwrap();
    let merged = merge(&ours.commit("ours"), &theirs.commit("theirs"), "merge").unwrap();
    assert_eq!(merged.parallel_edge_count().unwrap(), 3);
    assert_eq!(merged.weight("a", "b").unwrap(), 3);
}

/// Within one MATCH an edge is bound at most once: one undirected edge cannot form a two-edge
/// pattern.
#[test]
fn query_relationships_are_used_once() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let s = g.commit("");
    let r = chronograph_core::query(
        &s,
        "MATCH (x)-[r1]-(y)-[r2]-(z) RETURN count(*)",
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(r.rows, [vec![chronograph_core::Value::Int(0)]]);
}

/// Variable-length patterns follow paths up to their maximum length.
#[test]
fn query_variable_length_reaches_the_maximum() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1)])
        .unwrap();
    let s = g.commit("");
    let r = chronograph_core::query(
        &s,
        "MATCH (s)-[*1..3]->(t) WHERE id(s) = 'a' RETURN count(*)",
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(r.rows, [vec![chronograph_core::Value::Int(3)]]);
}

/// An aggregate in ORDER BY goes through the rows before the projection: a column with the name
/// of a variable does not hide it there.
#[test]
fn query_columns_do_not_hide_variables_from_aggregates() {
    let mut g = Graph::directed();
    for (id, v) in [("a", 1), ("b", 2)] {
        g.add_node_with_attrs(id, [("v", chronograph_core::Value::Int(v))])
            .unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "a", 1)]).unwrap();
    let r = chronograph_core::query(
        &g.commit(""),
        "MATCH (n)-->(m) RETURN m AS n, count(*) AS c ORDER BY sum(n.v) LIMIT 1",
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(r.rows[0][0], "b".into());
}

/// Text that nests deeper than 128 levels is refused before anything recurses into it.
#[test]
fn query_nesting_is_limited() {
    let s = Graph::directed().commit("");
    for levels in [128, 129] {
        let text = format!("RETURN {}1{}", "(".repeat(levels), ")".repeat(levels));
        let result = chronograph_core::query(&s, &text, &std::collections::BTreeMap::new());
        assert_eq!(result.is_ok(), levels == 128, "{levels}: {result:?}");
    }
}

fn run(g: &mut Graph, text: &str) -> chronograph_core::Result<chronograph_core::ExecuteResult> {
    chronograph_core::execute(g, text, &std::collections::BTreeMap::new())
}

/// A SET clause assigns at once, so two different values for one property are an error.
#[test]
fn execute_set_conflicts_are_errors() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.commit("base");
    let err = run(&mut g, "MATCH (n), (m) SET n.x = id(m)").unwrap_err();
    assert!(err.to_string().contains("conflicting SET"), "{err}");
    assert!(!g.has_uncommitted_edits());
    let r = run(&mut g, "MATCH (n), (m) SET n.x = 1").unwrap();
    assert_eq!(r.counters.properties_set, 2);
}

/// DELETE of a node that keeps a relationship needs DETACH.
#[test]
fn execute_delete_needs_detach_for_connected_nodes() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    assert!(run(&mut g, "MATCH (n) WHERE id(n) = 'a' DELETE n").is_err());
    assert!(g.has_node("a") && g.has_edge("a", "b"));
    run(&mut g, "MATCH (n) WHERE id(n) = 'a' DETACH DELETE n").unwrap();
    assert!(!g.has_node("a") && g.node_count() == 1);
}

/// MERGE works row by row: a row matches what the rows before it created.
#[test]
fn execute_merge_sees_the_rows_before() {
    let mut g = Graph::directed();
    let r = run(
        &mut g,
        "UNWIND [1, 2, 1, 2] AS i MERGE (n:N {v: i}) RETURN id(n)",
    )
    .unwrap();
    assert_eq!(r.counters.nodes_created, 2);
    let id = |s: &str| vec![chronograph_core::Value::from(s)];
    assert_eq!(r.rows, [id("0"), id("1"), id("0"), id("1")]);
    assert_eq!(g.node_count(), 2);
}

/// A node that an iteration of FOREACH deletes is null in the later ones, which cannot write it
/// back.
#[test]
fn execute_foreach_iterations_forget_deleted_nodes() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let text = "MATCH (a) FOREACH (k IN [1, 2] | SET a.v = k DELETE a) RETURN a";
    let r = run(&mut g, text).unwrap();
    assert_eq!(r.rows, [[chronograph_core::Value::Null]]);
    assert_eq!(
        (r.counters.nodes_deleted, r.counters.properties_set),
        (1, 1)
    );
    assert_eq!(g.node_count(), 0);
}

/// A variable of a deleted relationship does not mean the one created after it between the same
/// nodes.
#[test]
fn execute_recreated_relationships_are_other_ones() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let text = "MATCH (a)-[r]->(b) FOREACH (k IN [1] | DELETE r CREATE (a)-[:NEW]->(b)) \
                SET r.note = 'old' RETURN r";
    let r = run(&mut g, text).unwrap();
    assert_eq!(r.rows, [[chronograph_core::Value::Null]]);
    assert!(!g.edge_attrs("a", "b").unwrap().contains_key("note"));
}

/// MERGE matches the weighted relationship that it created before.
#[test]
fn execute_merge_matches_the_edge_weight() {
    let mut g = Graph::directed();
    for created in [1, 0] {
        let r = run(
            &mut g,
            "MERGE (:A)-[r:T {weight: 3}]->(:B) RETURN weight(r)",
        )
        .unwrap();
        assert_eq!(r.rows, [[chronograph_core::Value::Int(3)]]);
        assert_eq!(r.counters.edges_created, created);
    }
}

/// A failing statement leaves the workspace as it was, including the changes of the clauses
/// before the failure.
#[test]
fn execute_errors_leave_the_workspace_unchanged() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("base");
    let mut w = base.branch();
    let err = run(&mut w, "CREATE (:T) WITH 1 AS one MATCH (n) DELETE n").unwrap_err();
    assert!(err.to_string().contains("DETACH"), "{err}");
    assert!(!w.has_uncommitted_edits());
    assert_eq!((w.node_count(), w.edge_count()), (2, 1));
}

/// Copying a relationship leaves the edge weight alone, also if an attribute is called `weight`.
#[test]
fn execute_relationship_copies_keep_the_weight() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let shadow = [("weight", chronograph_core::Value::Int(7))];
    g.add_edge_with_attrs("a", "b", 4, shadow).unwrap();
    for text in ["MATCH ()-[r]->() SET r = r", "MATCH ()-[r]->() SET r += r"] {
        assert_eq!(run(&mut g, text).unwrap().counters.properties_set, 0);
        assert_eq!(g.weight("a", "b").unwrap(), 4);
    }
}

/// Generated node IDs count up from the node count and skip the IDs in use.
#[test]
fn execute_generated_ids_skip_taken_ones() {
    let mut g = Graph::directed();
    g.add_nodes(["2", "x"]).unwrap();
    let r = run(&mut g, "CREATE (n), (m) RETURN id(n), id(m)").unwrap();
    let id = chronograph_core::Value::from;
    assert_eq!(r.rows, [vec![id("3"), id("4")]]);
    assert!(g.has_node("2") && g.has_node("3") && g.has_node("4"));
}

/// The PageRank index follows node additions: teleport and dangling mass change everywhere.
#[test]
fn pagerank_index_tracks_node_additions() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let base = g.commit("");
    let index = chronograph_core::PageRankIndex::build(&base, 0.85, 1e-9).unwrap();
    g.add_node("d").unwrap();
    g.add_edge("d", "a", 1).unwrap();
    let next = g.commit("");
    let moved = index.at(&next).unwrap();
    let exact = chronograph_core::pagerank(
        &next,
        chronograph_core::PageRankOptions::new()
            .with_tolerance(0.0)
            .with_max_iterations(3000),
    )
    .unwrap();
    let distance: f64 = exact
        .scores()
        .iter()
        .map(|(id, x)| (moved.score(id).unwrap() - x).abs())
        .sum();
    assert!(distance <= 1e-9, "L1 distance {distance}");
}

/// A local index recomputes every node within its radius of a change.
#[test]
fn local_index_recomputes_the_whole_radius() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let base = g.commit("");
    let f = |s: &chronograph_core::Snapshot, id: &str| -> Result<chronograph_core::Value, Error> {
        let mut total = 0;
        for (n, _) in s.neighbors(id)? {
            if let Some(chronograph_core::Value::Int(w)) = s.node_attr(&n, "w")? {
                total += w;
            }
        }
        Ok(chronograph_core::Value::Int(total))
    };
    let index = chronograph_core::LocalIndex::build(&base, 1, f).unwrap();
    g.set_node_attr("b", "w", 5).unwrap();
    let moved = index.at(&g.commit(""), f).unwrap();
    assert_eq!(moved.value("a"), Some(chronograph_core::Value::Int(5)));
}

/// The dual program of Beale's example, on which the dual method cycles when it always takes the
/// largest infeasibility; the exact simplex switches to Bland's rule after a run of degenerate pivots
/// and must terminate.
#[test]
fn lp_beale_example_terminates() {
    use chronograph_core::Rational;
    use chronograph_core::lp::{LinearProgram, LpOptions, Relation};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let q = |s: &str| s.parse::<Rational>().unwrap();
        let zero = || Some(Rational::zero());
        let mut lp = LinearProgram::minimize();
        let x: Vec<usize> = ["0", "0", "1"]
            .iter()
            .map(|c| lp.add_variable(q(c), zero(), None).unwrap())
            .collect();
        let rows = [
            (["1/4", "1/2", "0"], "3/4"),
            (["-60", "-90", "0"], "-150"),
            (["-1/25", "-1/50", "1"], "1/50"),
            (["9", "3", "0"], "-6"),
        ];
        for (coefs, rhs) in rows {
            let row: Vec<(usize, Rational)> =
                x.iter().zip(coefs).map(|(&j, a)| (j, q(a))).collect();
            lp.add_constraint(row, Relation::GreaterEqual, q(rhs))
                .unwrap();
        }
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(false))
            .unwrap();
        tx.send(s.objective().cloned()).unwrap();
    });
    let objective = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the exact simplex cycles on Beale's example");
    assert_eq!(objective, Some("1/20".parse().unwrap()));
}

/// The floating-point simplex cannot tell the costs 1 and 1 + 2^-60 apart and stops at the wrong
/// vertex; the exact solution at it must show that, and lead away from it.
#[test]
fn lp_exact_reduced_costs_refute_a_misleading_float_basis() {
    use chronograph_core::lp::{LinearProgram, Relation};
    use chronograph_core::{BigInt, Rational};
    let one = || Rational::one();
    let tiny = Rational::new(1, BigInt::one() * BigInt::from(1u64 << 60)).unwrap();
    let mut lp = LinearProgram::maximize();
    let a = lp
        .add_variable(one(), Some(Rational::zero()), Some(one()))
        .unwrap();
    let b = lp
        .add_variable(&one() + &tiny, Some(Rational::zero()), Some(one()))
        .unwrap();
    lp.add_constraint([(a, one()), (b, one())], Relation::LessEqual, one())
        .unwrap();
    let s = lp.solve().unwrap();
    assert_eq!(s.values(), &[Rational::zero(), one()]);
}

/// An infeasible program is answered with multipliers that prove it.
#[test]
fn lp_infeasible_programs_return_verified_farkas_multipliers() {
    use chronograph_core::Rational;
    use chronograph_core::lp::{LinearProgram, LpOptions, LpStatus, Relation};
    let r = |v: i64| Rational::from(v);
    let mut lp = LinearProgram::minimize();
    let x = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    let y = lp.add_variable(r(2), Some(r(0)), None).unwrap();
    lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(1))
        .unwrap();
    lp.add_constraint([(x, r(1)), (y, r(2))], Relation::GreaterEqual, r(3))
        .unwrap();
    for guidance in [false, true] {
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(guidance))
            .unwrap();
        assert_eq!(s.status(), LpStatus::Infeasible);
        s.verify(&lp).unwrap();
    }
}

/// Column generation must price paths with the master problem's edge prices: this instance needs more
/// paths than the passes find that look for the first ones, and without prices all are alike.
#[test]
fn multicommodity_pricing_uses_the_edge_prices() {
    use chronograph_core::Rational;
    use chronograph_core::algorithms::{Commodity, FlowObjective, multicommodity_flow};
    let mut g = Graph::directed();
    g.add_nodes(["s", "t"]).unwrap();
    for i in 0..40 {
        let via = format!("m{i:02}");
        g.add_node(&via).unwrap();
        g.add_edge("s", &via, 1).unwrap();
        g.add_edge(&via, "t", 1).unwrap();
    }
    let snapshot = g.commit("forty routes");
    let flow = multicommodity_flow(
        &snapshot,
        &[Commodity::new("s", "t", None)],
        FlowObjective::MaxTotal,
    )
    .unwrap();
    assert_eq!(flow.value(), Some(&Rational::from(40)));
    assert!(flow.stats().rounds > 1, "{:?}", flow.stats());
}

fn datalog_dynamic(s: &chronograph_core::Snapshot, program: &str) -> chronograph_core::Datalog {
    chronograph_core::Datalog::build_with(
        s,
        program,
        chronograph_core::DatalogOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap()
}

/// The facts of a relation, as strings.
fn datalog_facts(d: &chronograph_core::Datalog, relation: &str) -> Vec<Vec<String>> {
    d.relation(relation)
        .unwrap()
        .iter()
        .map(|t| t.iter().map(|x| x.to_string()).collect())
        .collect()
}

/// An index moved to `target` must hold what a fresh evaluation there holds.
fn datalog_assert_fresh(d: &chronograph_core::Datalog, target: &chronograph_core::Snapshot) {
    let fresh = datalog_dynamic(target, d.program());
    for (relation, _) in fresh.relations() {
        assert_eq!(
            datalog_facts(d, &relation),
            datalog_facts(&fresh, &relation),
            "{relation}"
        );
    }
}

const DATALOG_TC: &str = "tc(X, Y) :- edge(X, Y).\ntc(X, Z) :- tc(X, Y), edge(Y, Z).";

/// A recursive fact deleted with one of its derivations comes back through another one.
#[test]
fn datalog_deletion_rederives_facts_with_another_derivation() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        .unwrap();
    let d = datalog_dynamic(&g.commit(""), DATALOG_TC);
    g.remove_edge("a", "c").unwrap();
    let target = g.commit("");
    let moved = d.at(&target).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert_eq!(moved.count("tc").unwrap(), 3);
    datalog_assert_fresh(&moved, &target);
}

/// Facts of one rank that only derive each other must go together: neither may keep the
/// other alive.
#[test]
fn datalog_facts_that_only_support_each_other_are_deleted() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "x", "y"]).unwrap();
    g.add_edges([("s", "x", 1), ("s", "y", 1), ("x", "y", 1), ("y", "x", 1)])
        .unwrap();
    let d = datalog_dynamic(&g.commit(""), DATALOG_TC);
    g.remove_edge("s", "x").unwrap();
    g.remove_edge("s", "y").unwrap();
    let target = g.commit("");
    let moved = d.at(&target).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    datalog_assert_fresh(&moved, &target);
}

/// Deleting a recursive fact rechecks the facts derived through it, transitively.
#[test]
fn datalog_deletions_reach_facts_derived_through_deleted_ones() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1)])
        .unwrap();
    let d = datalog_dynamic(&g.commit(""), DATALOG_TC);
    g.remove_edge("a", "b").unwrap();
    let target = g.commit("");
    let moved = d.at(&target).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    datalog_assert_fresh(&moved, &target);
}

/// Counting: a derivation whose two literals became true in the same update counts once, so
/// losing one of them later removes the fact.
#[test]
fn datalog_counting_counts_a_derivation_gained_twice_once() {
    let program = "two(X, Z) :- edge(X, Y), edge(Y, Z).";
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let d = datalog_dynamic(&g.commit(""), program);
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let d = d.at(&g.commit("")).unwrap();
    assert_eq!(d.count("two").unwrap(), 1);
    g.remove_edge("a", "b").unwrap();
    let target = g.commit("");
    let moved = d.at(&target).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert_eq!(moved.count("two").unwrap(), 0);
    datalog_assert_fresh(&moved, &target);
}

/// A fact under negation goes when the negated relation gains the fact it was missing.
#[test]
fn datalog_negation_follows_the_negated_relation() {
    let program = "linked(X) :- edge(X, _).\nisolated(X) :- node(X), !linked(X).";
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let d = datalog_dynamic(&g.commit(""), program);
    assert_eq!(d.count("isolated").unwrap(), 2);
    g.add_edge("a", "b", 1).unwrap();
    let target = g.commit("");
    let moved = d.at(&target).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert_eq!(
        datalog_facts(&moved, "isolated"),
        vec![vec!["\"b\"".to_string()]]
    );
    datalog_assert_fresh(&moved, &target);
}

/// An aggregate group whose matches were all lost in one update (each through both of its
/// literals) is recomputed: lost matches are found in the previous version.
#[test]
fn datalog_aggregate_groups_follow_lost_matches() {
    let program = "paths(X, N) :- node(X), N = count : { edge(X, Y), edge(Y, _) }.";
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let d = datalog_dynamic(&g.commit(""), program);
    assert!(d.contains("paths", &["a".into(), 1.into()]).unwrap());
    g.remove_edge("a", "b").unwrap();
    g.remove_edge("b", "c").unwrap();
    let target = g.commit("");
    let moved = d.at(&target).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert!(moved.contains("paths", &["a".into(), 0.into()]).unwrap());
    datalog_assert_fresh(&moved, &target);
}

/// The conservative policy does not maintain deletions: it rebuilds and says why.
#[test]
fn datalog_conservative_policy_rebuilds_after_a_deletion() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let d = chronograph_core::datalog(&g.commit(""), DATALOG_TC).unwrap();
    assert_eq!(d.policy(), UpdatePolicy::Conservative);
    g.remove_edge("a", "b").unwrap();
    let moved = d.at(&g.commit("")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert!(moved.stats().reason.is_some());
}

/// Sibling versions moved from one index get their own results.
#[test]
fn datalog_sibling_results_are_independent() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("");
    let d = datalog_dynamic(&base, DATALOG_TC);
    let mut left = base.branch();
    left.add_edge("b", "c", 1).unwrap();
    let left = left.commit("");
    let mut right = base.branch();
    right.add_edge("b", "d", 1).unwrap();
    let right = right.commit("");
    for target in [&left, &right] {
        datalog_assert_fresh(&d.at(target).unwrap(), target);
    }
    datalog_assert_fresh(&d, &base);
}

/// An explanation never uses a fact to justify itself, even when the recursive rule comes first
/// and the fact lies on a cycle.
#[test]
fn datalog_explanations_never_justify_a_fact_by_itself() {
    let program = "tc(X, Z) :- tc(X, Y), edge(Y, Z).\ntc(X, Y) :- edge(X, Y).";
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "a", 1)]).unwrap();
    let d = datalog_dynamic(&g.commit(""), program);
    for fact in d.relation("tc").unwrap() {
        let steps = d.explain("tc", &fact).unwrap().unwrap();
        for (k, step) in steps.iter().enumerate() {
            if let chronograph_core::datalog::StepKind::Rule { premises, .. } = &step.kind {
                assert!(premises.iter().all(|p| *p > k), "{steps:?}");
            }
        }
    }
}

// Standing queries (decision 71).

fn standing_dynamic(s: &chronograph_core::Snapshot, text: &str) -> chronograph_core::StandingQuery {
    chronograph_core::StandingQuery::build_with(
        s,
        text,
        &std::collections::BTreeMap::new(),
        chronograph_core::StandingOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap()
}

fn standing_assert_fresh(sq: &chronograph_core::StandingQuery) {
    let fresh = chronograph_core::query(sq.snapshot(), sq.text(), sq.params()).unwrap();
    assert_eq!(sq.result(), fresh, "{}", sq.text());
}

fn standing_ints(sq: &chronograph_core::StandingQuery) -> Vec<Vec<chronograph_core::Value>> {
    sq.result().rows
}

/// The matches an update loses are found on the previous version, where the removed edge still
/// exists.
#[test]
fn standing_lost_matches_are_found_on_the_previous_version() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    let sq = standing_dynamic(&g.commit(""), "MATCH (x)-->(y)-->(z) RETURN x, z");
    g.remove_edge("b", "c").unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert!(moved.result().rows.is_empty());
    standing_assert_fresh(&moved);
}

/// A new edge between unchanged nodes seeds the pattern step it can take.
#[test]
fn standing_new_edges_between_existing_nodes_seed_matches() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let sq = standing_dynamic(&g.commit(""), "MATCH (x)-->(y)-->(z) RETURN x, z");
    g.add_edge("b", "c", 1).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.result().rows.len(), 1);
    standing_assert_fresh(&moved);
}

/// A triangle closed by two new edges is found once: from its first step that binds a changed
/// edge, never again from the second, whose prefix must be unchanged.
#[test]
fn standing_a_triangle_closed_by_two_new_edges_counts_once() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y", "z"]).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let sq = standing_dynamic(
        &g.commit(""),
        "MATCH (a)-->(b)-->(c)-->(a) RETURN count(a) AS n",
    );
    g.add_edges([("y", "z", 1), ("z", "x", 1)]).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.stats().delta_rows, 3);
    assert_eq!(
        standing_ints(&moved),
        [vec![chronograph_core::Value::Int(3)]]
    );
    standing_assert_fresh(&moved);
}

/// A new node and its new edge are found once: the edge's seed skips the matches whose start,
/// the new node, is itself a seed of an earlier step.
#[test]
fn standing_a_new_node_and_its_edges_count_once() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y"]).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let sq = standing_dynamic(&g.commit(""), "MATCH (a)-->(b) RETURN count(a) AS n");
    g.add_node("w").unwrap();
    g.add_edge("w", "x", 1).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.stats().delta_rows, 1);
    assert_eq!(
        standing_ints(&moved),
        [vec![chronograph_core::Value::Int(2)]]
    );
    standing_assert_fresh(&moved);
}

/// An undirected edge is seeded in both orientations: the match here starts at its endpoint
/// with the larger ID.
#[test]
fn standing_undirected_edges_seed_both_orientations() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "z"]).unwrap();
    g.set_node_attr("z", "label", "A").unwrap();
    let sq = standing_dynamic(&g.commit(""), "MATCH (p:A)-->(q) RETURN p, q");
    g.add_edge("a", "z", 1).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.result().rows.len(), 1);
    standing_assert_fresh(&moved);
}

/// A label change is a change of the node: its matches are evaluated again.
#[test]
fn standing_label_changes_are_followed() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let sq = standing_dynamic(&g.commit(""), "MATCH (c:City)-->(d) RETURN c, d");
    g.set_node_attr("a", "label", "City").unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.result().rows.len(), 1);
    standing_assert_fresh(&moved);
}

/// A node's degree is part of what `degree(b)` reads: an edge elsewhere at `b` re-evaluates the
/// matches that bind `b`.
#[test]
fn standing_degree_changes_reach_the_matches_that_read_them() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let sq = standing_dynamic(
        &g.commit(""),
        "MATCH (x)-->(y) WHERE degree(y) > 1 RETURN x, y",
    );
    g.add_edge("c", "b", 1).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.result().rows.len(), 2);
    standing_assert_fresh(&moved);
}

/// `sum` maintained through counts subtracts the values of the members a group loses.
#[test]
fn standing_sums_subtract_the_values_of_lost_members() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 2), ("a", "c", 5)]).unwrap();
    let sq = standing_dynamic(
        &g.commit(""),
        "MATCH (x)-[r]->(y) RETURN x, sum(weight(r)) AS w",
    );
    g.remove_edge("a", "b").unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert_eq!(
        standing_ints(&moved),
        [vec![
            chronograph_core::Value::from("a"),
            chronograph_core::Value::Int(5)
        ]]
    );
    standing_assert_fresh(&moved);
}

/// The conservative policy does not maintain removals: it rebuilds and says why.
#[test]
fn standing_conservative_policy_rebuilds_after_a_removal() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let sq = chronograph_core::StandingQuery::build(
        &g.commit(""),
        "MATCH (x)-->(y) RETURN x, y",
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(sq.policy(), UpdatePolicy::Conservative);
    g.remove_edge("a", "b").unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert!(moved.stats().reason.is_some());
    standing_assert_fresh(&moved);
}

/// Sibling versions moved from one standing query get their own results.
#[test]
fn standing_sibling_results_are_independent() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("");
    let sq = standing_dynamic(&base, "MATCH (x)-->(y) RETURN x, y");
    let mut left = base.branch();
    left.add_edge("b", "c", 1).unwrap();
    let mut right = base.branch();
    right.add_edge("c", "d", 1).unwrap();
    for target in [left.commit(""), right.commit("")] {
        let moved = sq.at(&target).unwrap();
        assert!(moved.snapshot().same_version(&target));
        standing_assert_fresh(&moved);
    }
    standing_assert_fresh(&sq);
}

/// A row that an update loses and finds again unchanged is no change in the feed.
#[test]
fn standing_change_feeds_cancel_rows_lost_and_regained() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let sq = standing_dynamic(
        &g.commit(""),
        "MATCH (x)-[r]->(y) WHERE weight(r) > 0 RETURN x, y",
    );
    g.set_weight("a", "b", 5).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.stats().delta_rows, 2);
    let feed = sq.changes(&moved).unwrap();
    assert!(feed.added.is_empty() && feed.removed.is_empty(), "{feed:?}");
    assert_eq!(
        (moved.stats().added_rows, moved.stats().removed_rows),
        (0, 0)
    );
    // Nor is one that another match gives now.
    let sq = standing_dynamic(moved.snapshot(), "MATCH (x)-->(y) RETURN x");
    g.add_node("c").unwrap();
    g.remove_edge("a", "b").unwrap();
    g.add_edge("a", "c", 1).unwrap();
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.stats().delta_rows, 2);
    let feed = sq.changes(&moved).unwrap();
    assert!(feed.added.is_empty() && feed.removed.is_empty(), "{feed:?}");
}

/// Moves a standing query by one commit and checks its rows, and those of its change feed, against
/// fresh queries.
fn standing_follows(g: &mut Graph, text: &str, edit: impl FnOnce(&mut Graph)) {
    let sq = standing_dynamic(&g.commit(""), text);
    standing_assert_fresh(&sq);
    edit(g);
    let moved = sq.at(&g.commit("")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    standing_assert_fresh(&moved);
    let feed = sq.changes(&moved).unwrap();
    let before = sq.result().rows.len() + feed.added.len() - feed.removed.len();
    assert_eq!(before, moved.result().rows.len(), "{feed:?}");
}

/// A pair of changed matches of two unconnected patterns is found from the first of them only.
#[test]
fn standing_unconnected_patterns_count_two_changes_once() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let text = "MATCH (x)-->(y) MATCH (z)-->(w) RETURN count(z) AS pairs";
    standing_follows(&mut g, text, |g| {
        g.add_edges([("b", "c", 1), ("c", "d", 1)]).unwrap();
    });
}

/// A row of nulls goes when its `OPTIONAL MATCH` gets a match, and comes back without one.
#[test]
fn standing_optional_matches_trade_places_with_their_row_of_nulls() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y"]).unwrap();
    let text = "MATCH (a) OPTIONAL MATCH (a)-->(b) RETURN a, b";
    standing_follows(&mut g, text, |g| g.add_edge("x", "y", 1).unwrap());
    standing_follows(&mut g, text, |g| g.remove_edge("x", "y").unwrap());
}

/// A row of nulls that belongs to one of the two versions leads to no match of the other one.
#[test]
fn standing_a_row_of_nulls_of_one_version_is_no_prefix_in_the_other() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "y", "z"]).unwrap();
    let text = "MATCH (a) OPTIONAL MATCH (a)-[:T]->(b) MATCH (a)-[:U]->(c) RETURN a, b, c";
    standing_follows(&mut g, text, |g| {
        g.add_edge_with_attrs("x", "y", 1, [("type", "T".into())])
            .unwrap();
        g.add_edge_with_attrs("x", "z", 1, [("type", "U".into())])
            .unwrap();
    });
}

/// A changed edge matters to every trail through it, wherever it is on the trail.
#[test]
fn standing_trails_change_with_an_edge_in_their_middle() {
    let mut g = Graph::directed();
    g.add_nodes(["u", "v", "w", "x"]).unwrap();
    g.add_edges([("u", "v", 1), ("v", "w", 1), ("w", "x", 1)])
        .unwrap();
    let text = "MATCH (a)-[*1..3]->(b) RETURN a, b";
    standing_follows(&mut g, text, |g| g.remove_edge("v", "w").unwrap());
    standing_follows(&mut g, text, |g| g.add_edge("v", "w", 1).unwrap());
}

/// A query that holds a trail can read the nodes in its middle.
#[test]
fn standing_held_trails_change_with_a_node_in_their_middle() {
    let mut g = Graph::directed();
    g.add_nodes(["u", "v", "w"]).unwrap();
    g.add_edges([("u", "v", 1), ("v", "w", 1)]).unwrap();
    let text = "MATCH (a)-[p*2]->(b) RETURN [r IN p | endNode(r).k] AS ks";
    standing_follows(&mut g, text, |g| g.set_node_attr("v", "k", 1).unwrap());
}

/// A row that enters the page of a `WITH` pushes another one out, which did not change.
#[test]
fn standing_a_page_hands_on_the_rows_that_others_shift() {
    let mut g = Graph::directed();
    for (id, k) in [("a", 1), ("b", 2), ("c", 3)] {
        g.add_node_with_attrs(id, [("k", chronograph_core::Value::Int(k))])
            .unwrap();
    }
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])
        .unwrap();
    let text = "MATCH (x) WITH x ORDER BY x.k LIMIT 2 MATCH (x)-->(y) RETURN x, y";
    standing_follows(&mut g, text, |g| {
        g.add_node_with_attrs("d", [("k", 0.into())]).unwrap();
    });
    standing_follows(&mut g, text, |g| g.remove_node("d").unwrap());
}

/// A row that goes on from another one moves with it, also if its own values stay the same.
#[test]
fn standing_rows_move_with_the_rows_they_go_on_from() {
    let mut g = Graph::directed();
    for (id, k, label) in [("a", 1, "A"), ("b", 2, "B")] {
        g.add_node_with_attrs(id, [("k", k.into()), ("label", label.into())])
            .unwrap();
    }
    let text = "MATCH (n) WITH n ORDER BY n.k RETURN labels(n) AS l \
                UNION MATCH (n:C) RETURN labels(n) AS l";
    standing_follows(&mut g, text, |g| g.set_node_attr("a", "k", 3).unwrap());
}

/// What follows from a row that an update touched is evaluated for the row as a whole, and not
/// once more for a changed element behind it.
#[test]
fn standing_a_touched_row_goes_on_once() {
    let mut g = Graph::directed();
    g.add_nodes(["u", "v", "x", "y"]).unwrap();
    g.add_edges([("u", "x", 1), ("x", "y", 1)]).unwrap();
    let text = "MATCH (a)-->(b) WITH b, count(*) AS n MATCH (b)-->(c) RETURN count(c) AS all";
    standing_follows(&mut g, text, |g| {
        g.add_edges([("v", "x", 1), ("x", "v", 1)]).unwrap();
    });
}

const SHACL_PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
";

fn shacl_shapes(ttl: &str) -> chronograph_core::shacl::Shapes {
    chronograph_core::shacl::Shapes::parse(
        &format!("{SHACL_PREFIXES}{ttl}"),
        chronograph_core::rdf::Format::Turtle,
        None,
    )
    .unwrap()
}

fn shacl_load(g: &mut Graph, ttl: &str) -> chronograph_core::Snapshot {
    chronograph_core::rdf::load_into(
        g,
        &format!("{SHACL_PREFIXES}{ttl}"),
        chronograph_core::rdf::Format::Turtle,
        &Default::default(),
    )
    .unwrap();
    g.commit("")
}

/// Moves a dynamic validator from `ttl[0]` through the other versions, checking every version
/// against a fresh validation; returns the last validator.
fn shacl_history(shapes: &str, versions: &[&str]) -> chronograph_core::shacl::Validator {
    use chronograph_core::shacl::Validator;
    let shapes = shacl_shapes(shapes);
    let mut g = Graph::new_multi(true);
    let first = shacl_load(&mut g, versions[0]);
    let mut v = Validator::build_with(&first, &shapes, UpdatePolicy::Dynamic, None).unwrap();
    for ttl in &versions[1..] {
        let s = shacl_load(&mut g, ttl);
        v = v.at(&s).unwrap();
        let fresh = Validator::build(&s, &shapes).unwrap();
        assert_eq!(v.results(), fresh.results(), "{:?}", v.stats());
        assert_eq!(v.focus_node_count(), fresh.focus_node_count());
    }
    v
}

/// A triple read through an inverse step (from its object) seeds the dependency search.
#[test]
fn shacl_inverse_steps_seed_the_dependency_search() {
    let v = shacl_history(
        "ex:S sh:targetNode ex:a ;
           sh:property [ sh:path [ sh:inversePath ex:knows ] ; sh:maxCount 1 ] .",
        &[
            "ex:b ex:knows ex:a .",
            "ex:b ex:knows ex:a . ex:c ex:knows ex:a .",
        ],
    );
    assert_eq!(v.mode(), UpdateMode::Incremental);
    assert_eq!(v.result_count(), 1);
}

/// The dependency search follows the references from value nodes to nested shapes.
#[test]
fn shacl_dependency_search_follows_nested_shapes() {
    let v = shacl_history(
        "ex:S sh:targetNode ex:o ; sh:property [ sh:path ex:customer ; sh:node ex:C ] .
         ex:C sh:property [ sh:path ex:city ; sh:minCount 1 ] .",
        &[
            "ex:o ex:customer ex:k . ex:k ex:city \"Kyoto\" .",
            "ex:o ex:customer ex:k . ex:k ex:name \"K\" .",
        ],
    );
    assert_eq!(v.mode(), UpdateMode::Incremental);
    assert_eq!(v.result_count(), 1);
}

/// A node that becomes the object of a `sh:targetObjectsOf` predicate becomes a focus node.
#[test]
fn shacl_target_objects_of_follow_their_predicate() {
    let v = shacl_history(
        "ex:S sh:targetObjectsOf ex:owns ; sh:property [ sh:path ex:serial ; sh:minCount 1 ] .",
        &[
            "ex:a ex:name \"A\" .",
            "ex:a ex:name \"A\" ; ex:owns ex:car .",
        ],
    );
    assert_eq!(v.focus_node_count(), 1);
    assert_eq!(v.result_count(), 1);
}

/// An `rdfs:subClassOf` triple that makes a class's instances targets of a shape is noticed.
#[test]
fn shacl_subclass_changes_reach_class_targets() {
    let v = shacl_history(
        "ex:S sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
        &[
            "ex:s a ex:Student .",
            "ex:s a ex:Student . ex:Student rdfs:subClassOf ex:Person .",
        ],
    );
    assert_eq!(v.mode(), UpdateMode::Rebuild);
    assert_eq!(v.result_count(), 1);
}

/// The conservative policy rebuilds after a removal the shapes read.
#[test]
fn shacl_conservative_policy_rebuilds_after_a_removal() {
    use chronograph_core::shacl::Validator;
    let shapes =
        shacl_shapes("ex:S sh:targetNode ex:a ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .");
    let mut g = Graph::new_multi(true);
    let first = shacl_load(&mut g, "ex:a ex:name \"A\" .");
    let v = Validator::build(&first, &shapes).unwrap();
    let moved = v.at(&shacl_load(&mut g, "ex:a ex:nick \"A\" .")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert!(moved.stats().reason.as_deref().unwrap().contains("removed"));
    assert_eq!(moved.result_count(), 1);
}

/// Sibling versions moved from one validator get their own results.
#[test]
fn shacl_sibling_results_are_independent() {
    use chronograph_core::shacl::Validator;
    let shapes =
        shacl_shapes("ex:S sh:targetNode ex:a ; sh:property [ sh:path ex:name ; sh:maxCount 1 ] .");
    let mut g = Graph::new_multi(true);
    let base = shacl_load(&mut g, "ex:a ex:name \"A\" .");
    let v = Validator::build_with(&base, &shapes, UpdatePolicy::Dynamic, None).unwrap();
    let left = shacl_load(&mut base.branch(), "ex:a ex:name \"A\" , \"B\" .");
    let right = shacl_load(&mut base.branch(), "ex:a ex:name \"C\" .");
    assert_eq!(v.at(&left).unwrap().result_count(), 1);
    assert_eq!(v.at(&right).unwrap().result_count(), 0);
}

/// With `sh:qualifiedValueShapesDisjoint`, a value that conforms to a sibling shape does not
/// count.
#[test]
fn shacl_qualified_disjoint_values_exclude_sibling_shapes() {
    use chronograph_core::shacl::Validator;
    let shapes = shacl_shapes(
        "ex:S sh:targetNode ex:hand ;
           sh:property ex:Thumb , ex:Finger .
         ex:Thumb sh:path ex:digit ; sh:qualifiedValueShape [ sh:class ex:Thumb ] ;
           sh:qualifiedMinCount 1 ; sh:qualifiedValueShapesDisjoint true .
         ex:Finger sh:path ex:digit ; sh:qualifiedValueShape [ sh:class ex:Finger ] ;
           sh:qualifiedMinCount 1 ; sh:qualifiedValueShapesDisjoint true .",
    );
    let mut g = Graph::new_multi(true);
    let s = shacl_load(
        &mut g,
        "ex:hand ex:digit ex:d1 . ex:d1 a ex:Thumb , ex:Finger .",
    );
    let v = Validator::build(&s, &shapes).unwrap();
    assert_eq!(v.result_count(), 2, "{:?}", v.results());
}
