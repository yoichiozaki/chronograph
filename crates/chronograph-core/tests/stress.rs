//! Stress checks that run in isolated child processes (the test binary re-executes itself),
//! so a crash such as a stack overflow is contained and reported by the parent test. The
//! children also run on deliberately small thread stacks to prove the code is iterative.

use std::process::Command;
use std::thread;

use chronograph_core::{
    Attrs, Error, Graph, GraphDiff, Value, bfs, dfs, diff, merge, revert, sssp,
};

const CHILD: &str = "CHRONOGRAPH_STRESS_CHILD";
const SMALL_STACK: usize = 256 * 1024;

fn run_child(test: &str) {
    let exe = std::env::current_exe().expect("test binary path");
    let out = Command::new(exe)
        .args([
            test,
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .expect("spawn child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "child {test} failed: {:?}\n{stdout}\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains("CHILD OK") || stderr.contains("CHILD OK"),
        "child {test} did not finish\n{stdout}\n{stderr}"
    );
    for line in stdout
        .lines()
        .chain(stderr.lines())
        .filter(|l| l.contains("CHILD OK"))
    {
        eprintln!("[stress] {test}: {line}");
    }
}

fn commits() -> u64 {
    std::env::var("CHRONOGRAPH_DEEP_HISTORY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) {
            200_000
        } else {
            1_000_000
        })
}

#[test]
fn deep_history_drop_in_subprocess() {
    run_child("child_deep_history_drop");
}

#[test]
#[ignore = "executed as a child process by deep_history_drop_in_subprocess"]
fn child_deep_history_drop() {
    if std::env::var(CHILD).is_err() {
        return;
    }
    let n = commits();
    let worker = thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let mut g = Graph::directed();
            g.add_nodes(["a", "b"]).unwrap();
            let mut keep = Vec::new();
            for i in 0..n {
                if i % 2 == 0 {
                    g.add_edge("a", "b", i).unwrap();
                } else {
                    g.remove_edge("a", "b").unwrap();
                }
                let s = g.commit("");
                if i % (n / 4).max(1) == 0 {
                    keep.push(s);
                }
            }
            let tip = g.commit("tip");
            assert_eq!(tip.depth(), n); // the first commit is the depth-0 root
            drop(g);
            drop(keep);
            drop(tip); // the last owner of the whole metadata chain
        })
        .unwrap();
    worker
        .join()
        .expect("deep history dropped without overflow");
    println!("CHILD OK {n} commits");
}

#[test]
fn deep_cliques_in_subprocess() {
    run_child("child_deep_cliques_on_small_stack");
}

#[test]
#[ignore = "executed as a child process by deep_cliques_in_subprocess"]
fn child_deep_cliques_on_small_stack() {
    if std::env::var(CHILD).is_err() {
        return;
    }
    let graph = chronograph_core::algorithms::generators::complete_graph(320, false).unwrap();
    thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            let cliques = chronograph_core::algorithms::find_cliques(&graph).unwrap();
            assert_eq!(cliques.len(), 1);
            assert_eq!(cliques[0].len(), 320);
        })
        .unwrap()
        .join()
        .unwrap();
    println!("CHILD OK");
}

#[test]
fn chain_traversals_in_subprocess() {
    run_child("child_chain_traversals_on_small_stack");
}

#[test]
fn nested_merges_in_subprocess() {
    run_child("child_nested_merges_on_small_stack");
}

#[test]
#[ignore = "executed as a child process by nested_merges_in_subprocess"]
fn child_nested_merges_on_small_stack() {
    if std::env::var(CHILD).is_err() {
        return;
    }
    let n = commits() / 4;
    let worker = thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let mut g = Graph::directed();
            g.add_node("a").unwrap();
            let base = g.commit("base");
            let first = base.branch().commit("first");
            let mut tip = first.clone();
            for _ in 0..n {
                // Each merge commit is owned only by the next merge's record of it.
                tip = merge(&base.branch().commit(""), &tip, "").unwrap();
            }
            // Finding the first commit walks every merge record (iteratively), and so does the
            // ID of the last one, which covers them all.
            let undone = revert(&tip, first.version_id(), "undo").unwrap();
            assert_ne!(tip.commit_id(), undone.commit_id());
            assert_eq!(undone.parent_id(), Some(tip.version_id()));
            drop((g, base, first, undone));
            drop(tip); // the last owner of a chain of n merge records
        })
        .unwrap();
    worker
        .join()
        .expect("nested merges searched and dropped without overflow");
    println!("CHILD OK {n} nested merges");
}

#[test]
#[ignore = "executed as a child process by chain_traversals_in_subprocess"]
fn child_chain_traversals_on_small_stack() {
    if std::env::var(CHILD).is_err() {
        return;
    }
    let n = 100_000usize;
    let worker = thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let mut g = Graph::directed();
            g.add_nodes((0..n).map(|i| format!("c{i:06}"))).unwrap();
            g.add_edges((1..n).map(|i| (format!("c{:06}", i - 1), format!("c{i:06}"), 1)))
                .unwrap();
            let s = g.commit("chain");
            assert_eq!(dfs(&s, "c000000").unwrap().len(), n);
            assert_eq!(bfs(&s, "c000000").unwrap().len(), n);
            let p = sssp(&s, "c000000").unwrap();
            assert_eq!(p.path_to("c099999").unwrap().unwrap().len(), n);
        })
        .unwrap();
    worker
        .join()
        .expect("chain traversals completed on a small stack");
    println!("CHILD OK {n}-vertex chain");
}

/// A list (`map == false`) or map nested `levels` deep, built without recursion.
fn nested(levels: usize, map: bool) -> Value {
    let mut v = Value::Int(0);
    for _ in 0..levels {
        v = if map {
            let mut m = Attrs::new();
            m.insert("k".into(), v);
            Value::from(m)
        } else {
            Value::from(vec![v])
        };
    }
    v
}

#[test]
fn deep_attribute_values_in_subprocess() {
    run_child("child_deep_attribute_values_on_small_stack");
}

#[test]
#[ignore = "executed as a child process by deep_attribute_values_in_subprocess"]
fn child_deep_attribute_values_on_small_stack() {
    if std::env::var(CHILD).is_err() {
        return;
    }
    let levels = 200_000usize;
    let worker = thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let invalid = |r: Result<(), Error>| matches!(r, Err(Error::InvalidArgument(_)));
            let mut g = Graph::directed();
            g.add_nodes(["a", "b"]).unwrap();
            g.add_edge("a", "b", 1).unwrap();
            let base = g.commit("base");
            let mut w = base.branch();
            w.set_node_attr("a", "kept", 1).unwrap();
            for map in [false, true] {
                let deep = nested(levels, map);
                assert_eq!(deep.depth(), levels);
                assert!(invalid(w.set_node_attr("a", "deep", deep.clone())));
                assert!(invalid(w.set_edge_attr("a", "b", "deep", deep.clone())));
                assert!(invalid(
                    w.add_node_with_attrs("c", [("deep", deep.clone())])
                ));
                assert!(invalid(w.add_edge_with_attrs(
                    "b",
                    "a",
                    2,
                    [("deep", deep.clone())]
                )));
                let change = GraphDiff {
                    node_attr_changes: vec![("a".into(), "deep".into(), None, Some(deep.clone()))],
                    ..GraphDiff::default()
                };
                assert!(invalid(w.apply_diff(&change)));
                // A rejected value the call owns alone is dropped inside the call.
                assert!(invalid(w.set_node_attr("a", "deep", nested(levels, map))));
                let mut multi = Graph::new_multi(true);
                multi.add_nodes(["a", "b"]).unwrap();
                let attrs = [("deep", nested(levels, map))];
                assert!(multi.add_parallel_edge("a", "b", None, 1, attrs).is_err());
                assert_eq!(multi.commit("multi").edge_count(), 0);
                drop(change);
                drop(deep); // the last owner: dismantled level by level
            }
            assert!(w.has_uncommitted_edits() && !w.has_node("c"));
            let d = diff(&base, &w.commit("tip")).unwrap();
            let kept = ("a".into(), "kept".into(), None, Some(Value::Int(1)));
            assert_eq!((d.len(), d.node_attr_changes), (1, vec![kept]));
        })
        .unwrap();
    worker
        .join()
        .expect("deep values measured, rejected and dropped without overflow");
    println!("CHILD OK {levels}-level values");
}
