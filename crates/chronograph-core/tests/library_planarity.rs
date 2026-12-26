//! Planarity of the algorithm library on graphs with many components: the left-right test
//! reuses its per-node scratch across depth-first search roots.

use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::algorithms::generators::empty_graph;
use chronograph_core::algorithms::{Planarity, check_planarity, is_planar};
use chronograph_core::{Graph, Snapshot};

/// Runs `f` on another thread and fails if it does not return in ten minutes. What it guards
/// against takes hours; a busy machine takes minutes for what usually takes seconds.
fn in_time<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("the call did not return in ten minutes")
}

/// `pairs` independent edges and `isolated` isolated nodes.
fn matching(pairs: usize, isolated: usize) -> Snapshot {
    let mut g = Graph::undirected();
    let names: Vec<String> = (0..2 * pairs + isolated)
        .map(|i| format!("v{i:07}"))
        .collect();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for i in 0..pairs {
        g.add_edge(&names[2 * i], &names[2 * i + 1], 1).unwrap();
    }
    g.commit("matching")
}

#[test]
fn many_components_take_linear_time() {
    let s = empty_graph(1_000_000, false).unwrap();
    assert!(in_time(move || is_planar(&s).unwrap()));
    let s = matching(100_000, 100_000);
    let t = s.clone();
    assert!(in_time(move || is_planar(&t).unwrap()));
    let Planarity::Planar(embedding) = in_time(move || check_planarity(&s, false).unwrap()) else {
        panic!("not planar");
    };
    assert_eq!(embedding.len(), 300_000);
    for i in 0..100_000 {
        let (a, b) = (format!("v{:07}", 2 * i), format!("v{:07}", 2 * i + 1));
        assert_eq!(embedding[a.as_str()], [std::sync::Arc::from(b.as_str())]);
        assert_eq!(embedding[b.as_str()], [std::sync::Arc::from(a.as_str())]);
    }
    for i in 200_000..300_000 {
        assert!(embedding[format!("v{i:07}").as_str()].is_empty());
    }
}
