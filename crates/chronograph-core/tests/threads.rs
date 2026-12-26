//! G4: concurrent read-only queries and independent branch edits across threads.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::Duration;

use chronograph_core::{
    Components, Graph, ShortestPaths, Snapshot, UpdateMode, Value, connectivity, diff, sssp,
};

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn public_types_are_send_and_sync() {
    assert_send_sync::<Graph>();
    assert_send_sync::<Snapshot>();
    assert_send_sync::<ShortestPaths>();
    assert_send_sync::<Components>();
}

/// A node ID whose conversion reads a snapshot of the lineage it is used in, and counts calls.
struct Linked<'a>(&'a Snapshot, &'a AtomicUsize);

impl AsRef<str> for Linked<'_> {
    fn as_ref(&self) -> &str {
        self.1.fetch_add(1, Ordering::Relaxed);
        if self.0.has_node("anchor") {
            "linked"
        } else {
            "isolated"
        }
    }
}

#[test]
fn batch_id_conversions_run_once_and_outside_the_symbol_table_locks() {
    let (done, finished) = mpsc::channel();
    // On another thread: a conversion run under the lineage's lock would block (or panic)
    // instead of finishing.
    thread::spawn(move || {
        let mut root = Graph::directed();
        root.add_node("anchor").unwrap();
        let base = root.commit("root");
        let calls = AtomicUsize::new(0);
        let linked = || Linked(&base, &calls);
        let mut child = base.branch();
        child.add_nodes([linked()]).unwrap();
        let added = calls.load(Ordering::Relaxed);
        child.add_edges([(linked(), linked(), 1)]).unwrap();
        child.set_weights([(linked(), linked(), 2)]).unwrap();
        let weighted = child.commit("loop");
        child.remove_edges([(linked(), linked())]).unwrap();
        child.remove_nodes([linked()]).unwrap();
        let tip = child.commit("removed");
        done.send((
            added,
            calls.load(Ordering::Relaxed),
            weighted.edges(),
            base.nodes(),
            tip.nodes(),
        ))
        .unwrap();
    });
    let (added, total, edges, base_nodes, tip_nodes) = finished
        .recv_timeout(Duration::from_secs(60))
        .expect("batch edits with converting IDs finished");
    // One conversion per ID: the validated ID is the interned one.
    assert_eq!((added, total), (1, 8));
    let edges: Vec<(&str, &str, u64)> = edges.iter().map(|(u, v, w)| (&**u, &**v, *w)).collect();
    assert_eq!(edges, [("linked", "linked", 2)]);
    for nodes in [base_nodes, tip_nodes] {
        assert_eq!(nodes.iter().map(|n| &**n).collect::<Vec<_>>(), ["anchor"]);
    }
}

/// A key of a parallel edge that turns into another one when it is read again.
struct Turning(Cell<bool>);

impl AsRef<str> for Turning {
    fn as_ref(&self) -> &str {
        if self.0.replace(true) { "used" } else { "new" }
    }
}

#[test]
fn a_batch_of_parallel_edges_writes_the_keys_that_it_checked() {
    let none = Vec::<(&str, Value)>::new;
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", Some("used"), 1, none())
        .unwrap();
    let base = g.commit("base");
    let key = Turning(Cell::new(false));
    let keys = g.add_parallel_edges([("a", "b", Some(key), 7, none())]);
    assert_eq!(keys.unwrap(), ["new".into()]);
    let next = g.commit("next");
    assert_eq!(next.parallel_edge_count(), Ok(2));
    assert_eq!(next.weight("a", "b"), Ok(1));
    let read = Snapshot::from_bytes(&next.to_bytes()).unwrap();
    assert_eq!(read.parallel_edges(), next.parallel_edges());
    let back = next.parent().unwrap();
    assert_eq!(back.parallel_edges(), base.parallel_edges());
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
