//! Internal tests that need access to private storage (pointer identity, lineage metadata).

use std::sync::{Arc, Weak};

use crate::graph::Snapshot;
use crate::symbols::Handle;
use crate::version::VersionMeta;
use crate::*;

fn tokyo() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
        .unwrap();
    g.add_edge("Tokyo", "Nagoya", 3).unwrap();
    g.add_edge("Nagoya", "Osaka", 2).unwrap();
    g.add_edge("Tokyo", "Osaka", 9).unwrap();
    g.add_edge("Osaka", "Fukuoka", 4).unwrap();
    g.commit("baseline")
}

fn handle(s: &Snapshot, id: &str) -> Handle {
    s.resolve(id).unwrap()
}

fn meta_weak(s: &Snapshot) -> Weak<VersionMeta> {
    Arc::downgrade(&s.inner.meta)
}

#[test]
fn tokyo_what_if_with_fresh_recomputation() {
    let base = tokyo();
    let paths = sssp(&base, "Tokyo").unwrap();
    let mut express = base.branch();
    express.add_edge("Tokyo", "Fukuoka", 6).unwrap();
    let express = express.commit("new link");
    let mut outage = base.branch();
    outage.remove_edge("Nagoya", "Osaka").unwrap();
    let outage = outage.commit("closure");
    // Fresh builds on each branch (explicit full recomputation).
    let fast = sssp(&express, "Tokyo").unwrap();
    let slow = sssp(&outage, "Tokyo").unwrap();
    assert_eq!(paths.distance_to("Fukuoka").unwrap(), Some(9));
    assert_eq!(fast.distance_to("Fukuoka").unwrap(), Some(6));
    assert_eq!(slow.distance_to("Fukuoka").unwrap(), Some(13));
    // Parent untouched by both branches.
    assert_eq!(base.edge_count(), 4);
    assert!(base.has_edge("Nagoya", "Osaka"));
    assert!(!base.has_edge("Tokyo", "Fukuoka"));
    assert_eq!(
        sssp(&base, "Tokyo")
            .unwrap()
            .distance_to("Fukuoka")
            .unwrap(),
        Some(9)
    );
}

#[test]
fn siblings_are_isolated_from_each_other_and_from_parent() {
    let base = tokyo();
    let mut left = base.branch();
    let mut right = base.branch();
    left.add_node("Sendai").unwrap();
    left.add_edge("Tokyo", "Sendai", 4).unwrap();
    right.set_weight("Tokyo", "Nagoya", 1).unwrap();
    right.remove_node("Fukuoka").unwrap();
    // Uncommitted edits are invisible everywhere else.
    assert!(!right.has_node("Sendai"));
    assert!(!base.has_node("Sendai"));
    assert_eq!(base.weight("Tokyo", "Nagoya").unwrap(), 3);
    let l = left.commit("left");
    let r = right.commit("right");
    assert!(l.has_node("Fukuoka"));
    assert!(!r.has_node("Fukuoka"));
    assert!(!r.has_node("Sendai"));
    assert_eq!(l.weight("Tokyo", "Nagoya").unwrap(), 3);
    assert_eq!(r.weight("Tokyo", "Nagoya").unwrap(), 1);
    assert_eq!(base.node_count(), 4);
    assert_eq!(base.edges().len(), 4);
    // Sibling node handles are lineage-global: "Sendai" means the same thing everywhere.
    let mut r2 = r.branch();
    r2.add_node("Sendai").unwrap();
    let r2 = r2.commit("");
    assert_eq!(handle(&r2, "Sendai"), handle(&l, "Sendai"));
    assert_eq!(l.parent_id(), Some(base.version_id()));
    assert_eq!(r.parent_id(), Some(base.version_id()));
    assert_ne!(l.version_id(), r.version_id());
}

#[test]
fn branching_and_unchanged_commits_share_the_whole_trie() {
    let base = tokyo();
    let g = base.branch();
    assert!(g.state.nodes.ptr_eq(&base.state().nodes));
    let mut g = g;
    let same = g.commit("no edits");
    assert!(same.state().nodes.ptr_eq(&base.state().nodes));
    assert_ne!(same.version_id(), base.version_id());
    assert_eq!(same.parent_id(), Some(base.version_id()));
    let again = g.commit("still nothing");
    assert_ne!(again.version_id(), same.version_id());
    assert!(diff(&base, &again).unwrap().is_empty());
}

#[test]
fn single_sparse_edit_shares_unrelated_leaves_and_buckets() {
    let n = 20_000usize;
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(|i| format!("n{i:05}"))).unwrap();
    g.add_edges((0..n).map(|i| {
        (
            format!("n{i:05}"),
            format!("n{:05}", (i * 7 + 1) % n),
            (i % 13) as u64,
        )
    }))
    .unwrap();
    let base = g.commit("base");
    let mut child = base.branch();
    child.set_weight("n00010", "n00071", 99).unwrap();
    let st = child.storage_stats();
    let child = child.commit("one edit");
    let report = child.storage_sharing(&base);
    // Two node entries change (tail out-bucket, head in-bucket) → at most two leaves differ.
    assert!(report.leaves - report.shared_leaves <= 2, "{report:?}");
    assert!(report.leaves > 600);
    // Exactly the two touched buckets were rebuilt; every other bucket is shared.
    assert_eq!(report.buckets - report.shared_buckets, 2, "{report:?}");
    assert_eq!(st.buckets_rebuilt, 2);
    assert_eq!(st.bucket_entries_written, 2);
    // Path copying copied O(height) trie nodes per touched entry, not the trie.
    assert!(st.trie_nodes_copied <= 8, "{st:?}");
    let (hu, hv) = (handle(&base, "n00010"), handle(&base, "n00071"));
    assert_ne!(
        base.state().nodes.leaf_identity(hu as usize),
        child.state().nodes.leaf_identity(hu as usize)
    );
    let far = handle(&base, "n15000");
    assert_eq!(
        base.state().nodes.leaf_identity(far as usize),
        child.state().nodes.leaf_identity(far as usize)
    );
    assert!(Arc::ptr_eq(
        &base.state().entry(far).unwrap().out,
        &child.state().entry(far).unwrap().out
    ));
    assert!(!Arc::ptr_eq(
        &base.state().entry(hv).unwrap().inc,
        &child.state().entry(hv).unwrap().inc
    ));
    assert_eq!(base.weight("n00010", "n00071").unwrap(), 10);
    assert_eq!(child.weight("n00010", "n00071").unwrap(), 99);
}

#[test]
fn snapshot_survives_owner_drop_and_metadata_is_released() {
    let (snap, weak_root) = {
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b"]).unwrap();
        let root = g.commit("root");
        let weak_root = meta_weak(&root);
        g.add_edge("a", "b", 5).unwrap();
        let child = g.commit("child");
        drop(g);
        drop(root);
        (child, weak_root)
    };
    // The child keeps the lineage metadata (deltas) alive, not the workspace.
    assert!(weak_root.upgrade().is_some());
    assert_eq!(snap.weight("b", "a").unwrap(), 5);
    let paths = sssp(&snap, "a").unwrap();
    let weak_child = meta_weak(&snap);
    drop(snap);
    // The index keeps its version readable.
    assert_eq!(paths.distance_to("b").unwrap(), Some(5));
    assert!(weak_child.upgrade().is_some());
    drop(paths);
    assert!(weak_child.upgrade().is_none());
    assert!(weak_root.upgrade().is_none());
}

#[test]
fn dropping_a_branch_releases_its_versions_but_not_siblings() {
    let base = tokyo();
    let mut left = base.branch();
    left.add_edge("Fukuoka", "Tokyo", 1).unwrap();
    let l = left.commit("left");
    let mut right = base.branch();
    right.add_edge("Fukuoka", "Nagoya", 1).unwrap();
    let r = right.commit("right");
    let (wl, wr, wb) = (meta_weak(&l), meta_weak(&r), meta_weak(&base));
    drop((left, l));
    assert!(wl.upgrade().is_none());
    assert!(wr.upgrade().is_some());
    drop(base);
    assert!(
        wb.upgrade().is_some(),
        "right still needs its ancestor delta chain"
    );
    assert!(r.has_edge("Fukuoka", "Nagoya"));
    drop((right, r));
    assert!(wb.upgrade().is_none());
}

#[test]
fn deep_history_drops_without_recursion() {
    let mut g = Graph::directed();
    g.add_node("x").unwrap();
    let root = g.commit("root");
    let weak_root = meta_weak(&root);
    drop(root);
    for i in 0..200_000u64 {
        if i % 2 == 0 {
            g.add_node("y").unwrap();
        } else {
            g.remove_node("y").unwrap();
        }
        g.commit("");
    }
    let tip = g.commit("tip");
    assert_eq!(tip.depth(), 200_001);
    drop(g);
    assert!(weak_root.upgrade().is_some());
    drop(tip);
    assert!(weak_root.upgrade().is_none());
}

#[test]
fn failed_edits_leave_state_and_pending_changes_untouched() {
    let base = tokyo();
    let mut g = base.branch();
    g.set_weight("Tokyo", "Osaka", 7).unwrap();
    let before_nodes = g.node_count();
    let before_edges = g.edge_count();
    let errs = [
        g.add_node("").unwrap_err(),
        g.add_node("Tokyo").unwrap_err(),
        g.add_edge("Tokyo", "Nagoya", 1).unwrap_err(),
        g.add_edge("Tokyo", "Kyoto", 1).unwrap_err(),
        g.remove_edge("Osaka", "Tokyo").unwrap_err(),
        g.set_weight("Fukuoka", "Tokyo", 1).unwrap_err(),
        g.remove_node("Kyoto").unwrap_err(),
        g.add_nodes(["Kyoto", "Nara", "Kyoto"]).unwrap_err(),
        g.add_nodes(["Kyoto", "Osaka"]).unwrap_err(),
        g.add_edges([("Tokyo", "Fukuoka", 1), ("Tokyo", "Fukuoka", 2)])
            .unwrap_err(),
        g.add_edges([("Tokyo", "Fukuoka", 1), ("Nagoya", "Kyoto", 2)])
            .unwrap_err(),
        g.add_edges([("Fukuoka", "Tokyo", 1), ("Tokyo", "Nagoya", 2)])
            .unwrap_err(),
    ];
    let kinds: Vec<ErrorKind> = errs.iter().map(Error::kind).collect();
    use ErrorKind::*;
    assert_eq!(
        kinds,
        vec![
            InvalidValue,
            InvalidValue,
            InvalidValue,
            NotFound,
            NotFound,
            NotFound,
            NotFound,
            InvalidValue,
            InvalidValue,
            InvalidValue,
            NotFound,
            InvalidValue
        ]
    );
    assert_eq!(g.node_count(), before_nodes);
    assert_eq!(g.edge_count(), before_edges);
    assert!(!g.has_node("Kyoto") && !g.has_node("Nara"));
    assert!(!g.has_edge("Tokyo", "Fukuoka") && !g.has_edge("Fukuoka", "Tokyo"));
    let snap = g.commit("only the reweight");
    let d = diff(&base, &snap).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(
        d.weight_changes,
        vec![("Tokyo".into(), "Osaka".into(), 9, 7)]
    );
    // The pending set held exactly one normalized change.
    assert_eq!(snap.meta().delta.edges.len(), 1);
    assert!(snap.meta().delta.nodes.is_empty());
}

#[test]
fn undirected_edges_are_stored_once_logically_and_self_loops_count_once() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("b", "a", 2).unwrap();
    g.add_edge("c", "c", 0).unwrap();
    assert!(g.add_edge("a", "b", 3).is_err());
    assert!(g.add_edges([("a", "c", 1), ("c", "a", 1)]).is_err());
    let s = g.commit("");
    assert_eq!(s.edge_count(), 2);
    assert!(s.has_edge("a", "b") && s.has_edge("b", "a"));
    assert_eq!(s.weight("a", "b").unwrap(), 2);
    let e: Vec<(String, String, u64)> = s
        .edges()
        .into_iter()
        .map(|(u, v, w)| (u.to_string(), v.to_string(), w))
        .collect();
    assert_eq!(
        e,
        vec![("a".into(), "b".into(), 2), ("c".into(), "c".into(), 0)]
    );
    assert_eq!(s.neighbors("c").unwrap(), vec![("c".into(), 0)]);
    assert_eq!(s.neighbors("b").unwrap(), vec![("a".into(), 2)]);
    let mut g = s.branch();
    g.remove_node("c").unwrap();
    assert_eq!(g.edge_count(), 1);
    g.set_weight("a", "b", 5).unwrap();
    let t = g.commit("");
    assert_eq!(t.weight("b", "a").unwrap(), 5);
    assert_eq!(s.weight("b", "a").unwrap(), 2);
}

#[test]
fn directed_self_loop_and_remove_node_cleans_incident_edges() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "a", 1), ("a", "b", 2), ("c", "a", 3), ("b", "c", 4)])
        .unwrap();
    assert_eq!(g.edge_count(), 4);
    let s = g.commit("");
    let mut g = s.branch();
    g.remove_node("a").unwrap();
    assert_eq!(g.edge_count(), 1);
    g.add_node("a").unwrap();
    let t = g.commit("restored");
    assert_eq!(t.edges(), vec![("b".into(), "c".into(), 4)]);
    assert!(t.neighbors("a").unwrap().is_empty());
    assert!(t.predecessors("a").unwrap().is_empty());
    assert!(t.neighbors("c").unwrap().is_empty());
    assert_eq!(s.edge_count(), 4);
    let d = diff(&s, &t).unwrap();
    assert!(d.removed_nodes.is_empty() && d.added_nodes.is_empty());
    assert_eq!(d.removed_edges.len(), 3);
}

#[test]
fn snapshots_and_indexes_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Snapshot>();
    assert_send_sync::<Graph>();
    assert_send_sync::<ShortestPaths>();
    assert_send_sync::<Components>();
    assert_send_sync::<GraphDiff>();
}
