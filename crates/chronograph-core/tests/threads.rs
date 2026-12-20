//! G4: concurrent read-only queries and independent branch edits across threads.

use std::sync::{Arc, Barrier};
use std::thread;

use chronograph_core::{
    Components, Graph, ShortestPaths, Snapshot, UpdateMode, connectivity, diff, sssp,
};

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn public_types_are_send_and_sync() {
    assert_send_sync::<Graph>();
    assert_send_sync::<Snapshot>();
    assert_send_sync::<ShortestPaths>();
    assert_send_sync::<Components>();
}

#[test]
fn threads_branch_edit_and_query_while_parent_stays_correct() {
    let n = 2_000usize;
    let mut g = Graph::undirected();
    g.add_nodes((0..n).map(|i| format!("v{i:04}"))).unwrap();
    g.add_edges((1..n).map(|i| (format!("v{:04}", i - 1), format!("v{i:04}"), 2)))
        .unwrap();
    let base = g.commit("path");
    let paths = sssp(&base, "v0000").unwrap();
    let comps = connectivity(&base).unwrap();
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let (base, paths, comps, barrier) =
                (base.clone(), paths.clone(), comps.clone(), barrier.clone());
            thread::spawn(move || {
                barrier.wait();
                // Every thread queries the shared parent indexes while others edit.
                for k in (0..n).step_by(97) {
                    assert_eq!(
                        paths.distance_to(&format!("v{k:04}")).unwrap(),
                        Some(2 * k as u128)
                    );
                }
                let mut w = base.branch();
                let target = format!("v{:04}", n - 1 - t * 10);
                w.add_edge("v0000", &target, t as u64).unwrap();
                w.add_node(&format!("t{t}")).unwrap();
                let snap = w.commit(&format!("thread {t}"));
                let p = paths.at(&snap).unwrap();
                let c = comps.at(&snap).unwrap();
                assert_eq!(p.mode(), UpdateMode::Incremental);
                assert_eq!(p.distance_to(&target).unwrap(), Some(t as u128));
                assert_eq!(c.component_count(), 2);
                assert!(!c.connected(&format!("t{t}"), "v0000").unwrap());
                assert_eq!(diff(&base, &snap).unwrap().added_edges.len(), 1);
                (snap, p)
            })
        })
        .collect();
    let results: Vec<(Snapshot, ShortestPaths)> =
        handles.into_iter().map(|h| h.join().unwrap()).collect();
    // No edit leaked into the parent or between siblings.
    assert_eq!(base.edge_count(), n - 1);
    assert_eq!(
        paths.distance_to(&format!("v{:04}", n - 1)).unwrap(),
        Some(2 * (n as u128 - 1))
    );
    for (i, (snap, p)) in results.iter().enumerate() {
        assert_eq!(snap.edge_count(), n);
        assert!(!snap.has_node(&format!("t{}", (i + 1) % threads)));
        let d = diff(snap, &results[(i + 1) % threads].0).unwrap();
        assert_eq!((d.added_edges.len(), d.removed_edges.len()), (1, 1));
        assert!(!p.diff(&results[(i + 1) % threads].1).unwrap().is_empty());
    }
}
