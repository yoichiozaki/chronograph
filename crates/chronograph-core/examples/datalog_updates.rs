//! Fresh Datalog evaluation against incremental updates (`cargo run --release -p
//! chronograph-core --example datalog_updates [--quick]`).
//!
//! Two programs on generated graphs: transitive closure on a random DAG whose arcs reach a few
//! positions ahead (every node reaches most later nodes) and same generation on a random tree.
//! For batches of 1, 10 and 100 random arc insertions and deletions, each over 5 scenarios (3
//! with `--quick`; sibling branches of one base version), it times `Datalog::at` from the base
//! index (dynamic policy) and a fresh `Datalog::build_with` on the same target, and checks that
//! both give the same relation (outside the timed sections). Medians over the scenarios; the
//! ratio is fresh time divided by update time; `changed` is the number of facts gained or lost;
//! `overdeleted` and `copied` describe the updates that stayed incremental (`-` if none did);
//! `work` counts the work units of the update (with the rebuild, if it fell back to one).

use std::time::{Duration, Instant};

use chronograph_core::datalog::{Datalog, DatalogOptions};
use chronograph_core::{Graph, Snapshot, UpdateMode, UpdatePolicy};

/// SplitMix64: deterministic and identical on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn name(i: usize) -> String {
    format!("v{i:06}")
}

/// `n` nodes; every node gets `out` arcs to nodes at most `span` positions ahead.
fn dag(n: usize, out: usize, span: usize, seed: u64) -> Graph {
    let mut rng = Rng(seed);
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(name)).unwrap();
    for i in 0..n {
        for _ in 0..out {
            let j = i + 1 + rng.below(span);
            if j < n {
                let _ = g.add_edge(&name(i), &name(j), 1);
            }
        }
    }
    g
}

/// A random tree: the parent of node `i > 0` is one of the `span` nodes before it.
fn tree(n: usize, span: usize, seed: u64) -> Graph {
    let mut rng = Rng(seed);
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(name)).unwrap();
    for i in 1..n {
        let p = i - 1 - rng.below(span.min(i));
        g.add_edge(&name(p), &name(i), 1).unwrap();
    }
    g
}

const TC: &str = "tc(X, Y) :- edge(X, Y).\ntc(X, Z) :- tc(X, Y), edge(Y, Z).";
const SG: &str = "sg(X, Y) :- edge(P, X), edge(P, Y), X != Y.\n\
                  sg(X, Y) :- edge(A, X), sg(A, B), edge(B, Y).";

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

fn median_u64(mut xs: Vec<u64>) -> u64 {
    xs.sort_unstable();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// A batch of `size` random arc insertions (forward arcs within `span`) or deletions.
fn batch(base: &Snapshot, insert: bool, size: usize, span: usize, rng: &mut Rng) -> Snapshot {
    let mut g = base.branch();
    let n = base.node_count();
    let edges = base.edges();
    let mut done = 0;
    while done < size {
        if insert {
            let i = rng.below(n);
            let j = i + 1 + rng.below(span);
            if j < n && g.add_edge(&name(i), &name(j), 1).is_ok() {
                done += 1;
            }
        } else {
            let (u, v, _) = &edges[rng.below(edges.len())];
            if g.remove_edge(u, v).is_ok() {
                done += 1;
            }
        }
    }
    g.commit("batch")
}

fn run(label: &str, program: &str, rel: &str, base: &Snapshot, span: usize, scenarios: usize) {
    let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
    let mut builds = Vec::new();
    let mut idx = None;
    for _ in 0..3 {
        let t = Instant::now();
        let d = Datalog::build_with(base, program, options).unwrap();
        builds.push(t.elapsed());
        idx = Some(d);
    }
    let idx = idx.unwrap();
    println!(
        "{label}: {} nodes, {} arcs, {} {rel} facts, fresh build {:.1} ms (median of 3), work {}",
        base.node_count(),
        base.edge_count(),
        idx.count(rel).unwrap(),
        ms(median(builds)),
        idx.stats().work
    );
    println!(
        "  {:<6} {:>5} {:>10} {:>10} {:>9} {:>11} {:>9} {:>11} {:>8} {:>9} {:>10}",
        "batch",
        "size",
        "fresh ms",
        "update ms",
        "ratio",
        "incremental",
        "changed",
        "overdeleted",
        "copied",
        "work",
        "fresh work"
    );
    let base_count = idx.count(rel).unwrap();
    let mut rng = Rng(0xD47A_1060);
    for insert in [true, false] {
        for size in [1usize, 10, 100] {
            let (mut fresh, mut update) = (Vec::new(), Vec::new());
            let (mut changed, mut work, mut fresh_work) = (Vec::new(), Vec::new(), Vec::new());
            // Counters of the updates that stayed incremental.
            let (mut overdeleted, mut copied) = (Vec::new(), Vec::new());
            for _ in 0..scenarios {
                let target = batch(base, insert, size, span, &mut rng);
                let t = Instant::now();
                let moved = idx.at(&target).unwrap();
                update.push(t.elapsed());
                let t = Instant::now();
                let rebuilt = Datalog::build_with(&target, program, options).unwrap();
                fresh.push(t.elapsed());
                assert_eq!(moved.relation(rel).unwrap(), rebuilt.relation(rel).unwrap());
                // Both programs are monotone and a batch only inserts or only deletes arcs, so
                // the facts gained or lost are the difference of the counts.
                changed.push(moved.count(rel).unwrap().abs_diff(base_count) as u64);
                let s = moved.stats();
                if moved.mode() == UpdateMode::Incremental {
                    overdeleted.push(s.overdeleted_facts);
                    copied.push(s.copied_blocks);
                }
                work.push(s.work);
                fresh_work.push(rebuilt.stats().work);
            }
            let (f, u) = (median(fresh), median(update));
            let some = |xs: Vec<u64>| {
                if xs.is_empty() {
                    "-".to_string()
                } else {
                    median_u64(xs).to_string()
                }
            };
            println!(
                "  {:<6} {:>5} {:>10.2} {:>10.3} {:>9.1} {:>8}/{:<2} {:>9} {:>11} {:>8} {:>9} {:>10}",
                if insert { "insert" } else { "delete" },
                size,
                ms(f),
                ms(u),
                f.as_secs_f64() / u.as_secs_f64(),
                overdeleted.len(),
                scenarios,
                median_u64(changed),
                some(overdeleted),
                some(copied),
                median_u64(work),
                median_u64(fresh_work),
            );
        }
    }
}
fn main() {
    let quick = std::env::args().any(|a| a == "--quick");
    let scenarios = if quick { 3 } else { 5 };
    let (n_dag, n_tree) = if quick { (400, 1_500) } else { (2_000, 6_000) };
    let dag_span = 12;
    let mut g = dag(n_dag, 2, dag_span, 1);
    run("tc/dag", TC, "tc", &g.commit("dag"), dag_span, scenarios);
    let mut t = tree(n_tree, 40, 2);
    run("sg/tree", SG, "sg", &t.commit("tree"), 40, scenarios);
}
