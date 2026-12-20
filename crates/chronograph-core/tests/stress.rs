//! Stress checks that run in isolated child processes (the test binary re-executes itself),
//! so a crash such as a stack overflow is contained and reported by the parent test. The
//! children also run on deliberately small thread stacks to prove the code is iterative.

use std::process::Command;
use std::thread;

use chronograph_core::{Graph, bfs, dfs, sssp};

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
fn chain_traversals_in_subprocess() {
    run_child("child_chain_traversals_on_small_stack");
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
