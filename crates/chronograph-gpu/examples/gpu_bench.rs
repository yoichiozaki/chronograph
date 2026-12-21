//! CPU against GPU on a large random directed graph, with every result checked against the CPU:
//!
//! ```text
//! cargo run --release --locked --manifest-path crates/chronograph-gpu/Cargo.toml \
//!     --target-dir target --example gpu_bench -- [nodes] [arcs]
//! ```
//!
//! `nodes` defaults to 1,000,000 and `arcs` to five per node; arcs join distinct nodes and are
//! never repeated, so a request for more than `nodes * (nodes - 1)` is an error.
//!
//! Every time is the best of three runs. "gpu" runs on a graph already copied to the device
//! (`Gpu::upload`, the way to run several kernels); "gpu one-shot" also copies the adjacency to
//! the device each time. Both CPU and GPU start from the snapshot's cached compressed
//! adjacency, whose one-time build is reported separately. Every run is checked outside its
//! timed region before its time counts: each CPU run must repeat the first (the reference), and
//! each GPU result (an untimed warm-up, the timed runs and the one-shot runs) must equal it, or
//! for PageRank match its node IDs with finite scores within `1e-5` in L1. An error or a mismatch
//! stops the benchmark with exit status 1 instead of printing a time.

use std::collections::{BTreeMap, HashSet};
use std::fmt::{Debug, Display};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chronograph_core::algorithms as alg;
use chronograph_core::{Graph, PageRankOptions};
use chronograph_gpu::{Gpu, GpuPageRank};

/// Runs per measurement; the fastest counts.
const RUNS: usize = 3;

/// Largest accepted L1 difference between the GPU's `f32` PageRank and the CPU's (the bound of
/// the integration tests).
const PAGERANK_L1: f64 = 1e-5;

/// The fastest of `RUNS` timed calls of `f`. Each result is checked outside the timed region;
/// an error or a failed check fails the measurement, so a wrong or failed run is never timed.
fn fastest<T, E: Display>(
    what: &str,
    mut f: impl FnMut() -> Result<T, E>,
    mut check: impl FnMut(&T) -> Result<(), String>,
) -> Result<Duration, String> {
    let mut best = Duration::MAX;
    for run in 1..=RUNS {
        let start = Instant::now();
        let out = f();
        let elapsed = start.elapsed();
        let out = out.map_err(|e| format!("{what}, run {run}: {e}"))?;
        check(&out).map_err(|e| format!("{what}, run {run}: {e}"))?;
        best = best.min(elapsed);
    }
    Ok(best)
}

/// The times of one kernel, and the largest deviation from the CPU that the checks accepted
/// (`None` when every GPU result was equal).
#[derive(Debug)]
struct Row {
    cpu: Duration,
    gpu: Duration,
    once: Duration,
    deviation: Option<f64>,
}

/// Measures one kernel. The first CPU result is the reference: every later CPU run must be
/// `same` as it, and every GPU result — an untimed warm-up on the uploaded graph, then the timed
/// runs of `gpu` and of the one-shot `once` — must pass `check` against it, which returns the
/// deviation it accepted (`None` for an exact match).
fn measure<R, G, E: Display, F: Display>(
    mut cpu: impl FnMut() -> Result<R, E>,
    mut gpu: impl FnMut() -> Result<G, F>,
    mut once: impl FnMut() -> Result<G, F>,
    same: impl Fn(&R, &R) -> bool,
    check: impl Fn(&R, &G) -> Result<Option<f64>, String>,
) -> Result<Row, String> {
    let reference = cpu().map_err(|e| format!("CPU: {e}"))?;
    let cpu_time = fastest("CPU", &mut cpu, |r| {
        if same(&reference, r) {
            Ok(())
        } else {
            Err("the result differs from the first CPU run".into())
        }
    })?;
    let mut deviation: Option<f64> = None;
    let mut accept = |g: &G| -> Result<(), String> {
        if let Some(d) = check(&reference, g)? {
            deviation = Some(deviation.map_or(d, |worst: f64| worst.max(d)));
        }
        Ok(())
    };
    let warm_up = gpu().map_err(|e| format!("GPU warm-up: {e}"))?;
    accept(&warm_up).map_err(|e| format!("GPU warm-up: {e}"))?;
    let gpu_time = fastest("GPU", &mut gpu, &mut accept)?;
    let once_time = fastest("GPU one-shot", &mut once, &mut accept)?;
    Ok(Row {
        cpu: cpu_time,
        gpu: gpu_time,
        once: once_time,
        deviation,
    })
}

/// Exact comparison of a CPU node map with the GPU's `(node, value)` pairs in ID order.
fn equal_values<A: Copy + Into<u128> + Debug, B: Copy + Into<u128> + Debug>(
    cpu: &BTreeMap<Arc<str>, A>,
    gpu: &[(Arc<str>, B)],
) -> Result<Option<f64>, String> {
    if cpu.len() != gpu.len() {
        return Err(format!(
            "{} values where the CPU has {}",
            gpu.len(),
            cpu.len()
        ));
    }
    for ((id, x), (gpu_id, y)) in cpu.iter().zip(gpu) {
        if id != gpu_id || (*x).into() != (*y).into() {
            return Err(format!("({gpu_id}, {y:?}) where the CPU has ({id}, {x:?})"));
        }
    }
    Ok(None)
}

/// Exact comparison of component lists.
fn equal_components(cpu: &[Vec<Arc<str>>], gpu: &[Vec<Arc<str>>]) -> Result<Option<f64>, String> {
    if cpu.len() != gpu.len() {
        return Err(format!(
            "{} components where the CPU has {}",
            gpu.len(),
            cpu.len()
        ));
    }
    match cpu.iter().zip(gpu).position(|(a, b)| a != b) {
        Some(i) => Err(format!("component {i} differs from the CPU's")),
        None => Ok(None),
    }
}

/// The L1 difference of the GPU's PageRank scores from the CPU's, which must be finite, for the
/// same nodes in the same order, and at most `PAGERANK_L1`.
fn close_scores(cpu: &[(Arc<str>, f64)], gpu: &GpuPageRank) -> Result<Option<f64>, String> {
    if cpu.len() != gpu.scores.len() {
        return Err(format!(
            "{} scores where the CPU has {}",
            gpu.scores.len(),
            cpu.len()
        ));
    }
    let mut l1 = 0.0;
    for ((id, x), (gpu_id, y)) in cpu.iter().zip(&gpu.scores) {
        if id != gpu_id {
            return Err(format!("a score for {gpu_id} where the CPU has {id}"));
        }
        if !y.is_finite() {
            return Err(format!("score {y} for {id}"));
        }
        l1 += (x - y).abs();
    }
    if l1 <= PAGERANK_L1 {
        Ok(Some(l1))
    } else {
        Err(format!("L1 difference {l1:e} exceeds {PAGERANK_L1:e}"))
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// The command line `[nodes] [arcs]`: 1,000,000 nodes by default, and five arcs per node unless
/// `arcs` is given (at most every ordered pair of distinct nodes, the most a graph without
/// self-loops or repeated arcs has).
fn parse_args(args: &[String]) -> Result<(usize, usize), String> {
    if args.len() > 2 {
        return Err(format!(
            "expected at most two arguments, [nodes] [arcs], not {}",
            args.len()
        ));
    }
    let number = |text: &str, what: &str| {
        text.parse::<usize>()
            .map_err(|_| format!("{what} must be a nonnegative integer, not {text:?}"))
    };
    let n = match args.first() {
        Some(text) => number(text, "nodes")?,
        None => 1_000_000,
    };
    if n == 0 {
        return Err("the graph needs at least one node".into());
    }
    let pairs = n
        .checked_mul(n - 1)
        .ok_or_else(|| format!("{n} nodes are too many"))?;
    let m = match args.get(1) {
        Some(text) => number(text, "arcs")?,
        None => n.saturating_mul(5).min(pairs),
    };
    if m > pairs {
        return Err(format!(
            "{n} node(s) have at most {pairs} arcs between distinct nodes, not {m}"
        ));
    }
    Ok((n, m))
}

fn random_node(next: &mut impl FnMut() -> u64, n: usize) -> usize {
    (next() % n as u64) as usize
}

/// `m` distinct random arcs between distinct nodes of `0..n`, weights 1..=100 (`m` at most
/// `n * (n - 1)`, as `parse_args` checks). Up to half of all pairs, pairs are drawn until `m` are
/// distinct; denser graphs draw the pairs to leave out instead and list the others, so the
/// expected number of draws is at most four times the smaller of `m` and the pairs left out.
fn random_arcs(n: usize, m: usize, next: &mut impl FnMut() -> u64) -> Vec<(usize, usize, u64)> {
    let pairs = n * (n - 1);
    let mut arcs = Vec::with_capacity(m);
    if m <= pairs / 2 {
        let mut seen = HashSet::with_capacity(m);
        while arcs.len() < m {
            let (u, v) = (random_node(next, n), random_node(next, n));
            if u != v && seen.insert((u, v)) {
                arcs.push((u, v, 1 + next() % 100));
            }
        }
    } else {
        let mut left_out = HashSet::with_capacity(pairs - m);
        while left_out.len() < pairs - m {
            let (u, v) = (random_node(next, n), random_node(next, n));
            if u != v {
                left_out.insert((u, v));
            }
        }
        for u in 0..n {
            for v in (0..n).filter(|&v| v != u && !left_out.contains(&(u, v))) {
                arcs.push((u, v, 1 + next() % 100));
            }
        }
    }
    arcs
}

/// Prints a table row; every result behind it passed its check.
fn report(name: &str, row: &Row) {
    let check = match row.deviation {
        None => "equal".to_string(),
        Some(l1) => format!("L1 difference at most {l1:.2e}"),
    };
    println!(
        "| {name} | {:.1} | {:.1} | {:.1} | {:.2}x | {check} |",
        ms(row.cpu),
        ms(row.gpu),
        ms(row.once),
        row.cpu.as_secs_f64() / row.gpu.as_secs_f64()
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (n, m) = parse_args(&args).map_err(|e| format!("gpu_bench [nodes] [arcs]: {e}"))?;
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    let ids: Vec<String> = (0..n).map(|i| format!("{i:08}")).collect();
    let arcs = random_arcs(n, m, &mut next);
    let mut g = Graph::directed();
    g.add_nodes(ids.iter().map(String::as_str))?;
    g.add_edges(
        arcs.iter()
            .map(|&(u, v, w)| (ids[u].as_str(), ids[v].as_str(), w)),
    )?;
    let s = g.commit("benchmark");
    drop(arcs);
    let gpu = Gpu::new()?;
    println!("graph: {n} nodes, {m} arcs (directed, weights 1..=100)");
    println!("adapter: {:?}", gpu.adapter());
    let start = Instant::now();
    alg::compressed_adjacency(&s);
    println!(
        "compressed adjacency (built once per snapshot, shared by CPU and GPU): {:.1} ms",
        ms(start.elapsed())
    );
    let graph = gpu.upload(&s)?;
    let source = ids[0].as_str();
    println!();
    println!("| kernel | cpu ms | gpu ms | gpu one-shot ms | speedup | check |");
    println!("|---|---:|---:|---:|---:|---|");

    let kernel = |name: &str, row: Result<Row, String>| -> Result<(), String> {
        report(name, &row.map_err(|e| format!("{name}: {e}"))?);
        Ok(())
    };
    kernel(
        "BFS levels",
        measure(
            || alg::single_source_shortest_path_length(&s, source, false, None),
            || graph.bfs_levels(source),
            || gpu.bfs_levels(&s, source),
            |a, b| a == b,
            |cpu, got| equal_values(cpu, got),
        ),
    )?;
    kernel(
        "shortest paths",
        measure(
            || alg::single_source_shortest_path_length(&s, source, true, None),
            || graph.shortest_path_lengths(source),
            || gpu.shortest_path_lengths(&s, source),
            |a, b| a == b,
            |cpu, got| equal_values(cpu, got),
        ),
    )?;
    kernel(
        "weak components",
        measure(
            || alg::weakly_connected_components(&s),
            || graph.connected_components(),
            || gpu.connected_components(&s),
            |a, b| a == b,
            |cpu, got| equal_components(cpu, got),
        ),
    )?;
    let options = PageRankOptions::default()
        .with_tolerance(0.0)
        .with_max_iterations(30);
    kernel(
        "PageRank, 30 iterations",
        measure(
            || chronograph_core::pagerank(&s, options),
            || graph.pagerank(options),
            || gpu.pagerank(&s, options),
            |a, b| a.scores() == b.scores(),
            |cpu, got| close_scores(cpu.scores(), got),
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sequence of results, one per call.
    fn calls<T: Clone>(results: Vec<Result<T, String>>) -> impl FnMut() -> Result<T, String> {
        let mut i = 0;
        move || {
            i += 1;
            results[i - 1].clone()
        }
    }

    fn exact(a: &u32, b: &u32) -> Result<Option<f64>, String> {
        if a == b {
            Ok(None)
        } else {
            Err(format!("{b} where the CPU has {a}"))
        }
    }

    #[test]
    fn every_timed_run_is_checked() {
        let is_one = |x: &u32| if *x == 1 { Ok(()) } else { Err("wrong".into()) };
        assert!(fastest("t", calls(vec![Ok(1), Ok(1), Ok(1)]), is_one).is_ok());
        // A wrong first or second result, or an error, fails even when the last run is right.
        for results in [
            vec![Ok(2), Ok(1), Ok(1)],
            vec![Ok(1), Ok(2), Ok(1)],
            vec![Err("lost".to_string()), Ok(1), Ok(1)],
            vec![Ok(1), Ok(1), Ok(3)],
        ] {
            assert!(
                fastest("t", calls(results.clone()), is_one).is_err(),
                "{results:?}"
            );
        }
    }

    #[test]
    fn a_kernel_fails_on_any_wrong_or_failed_result() {
        let run = |cpu: Vec<Result<u32, String>>,
                   gpu: Vec<Result<u32, String>>,
                   once: Vec<Result<u32, String>>| {
            measure(calls(cpu), calls(gpu), calls(once), |a, b| a == b, exact)
        };
        let ok = || vec![Ok(7); RUNS + 1];
        let row = run(ok(), ok(), ok()).unwrap();
        assert_eq!(row.deviation, None);
        let mut wrong_once = ok();
        wrong_once[0] = Ok(8);
        assert!(
            run(ok(), ok(), wrong_once).is_err(),
            "a mismatched one-shot run"
        );
        let mut wrong_warm_up = ok();
        wrong_warm_up[0] = Ok(8);
        assert!(run(ok(), wrong_warm_up, ok()).is_err(), "a wrong warm-up");
        let mut failed = ok();
        failed[2] = Err("device lost".into());
        assert!(run(ok(), failed, ok()).is_err(), "a failed timed run");
        let mut unstable = ok();
        unstable[1] = Ok(9);
        assert!(
            run(unstable, ok(), ok()).is_err(),
            "a CPU run unlike the first"
        );
        assert!(
            run(vec![Err("bad".into())], ok(), ok()).is_err(),
            "a failed CPU reference"
        );
    }

    #[test]
    fn pagerank_scores_must_match_the_cpu() {
        let id = |s: &str| Arc::<str>::from(s);
        let cpu = vec![(id("a"), 0.25), (id("b"), 0.75)];
        let gpu = |scores: Vec<(Arc<str>, f64)>| GpuPageRank {
            scores,
            iterations: 30,
            converged: false,
            last_change: 0.0,
        };
        let l1 = close_scores(&cpu, &gpu(vec![(id("a"), 0.25 + 1e-7), (id("b"), 0.75)]));
        assert!(matches!(l1, Ok(Some(d)) if d > 0.0 && d < 2e-7), "{l1:?}");
        for (what, scores) in [
            ("truncated", vec![(id("a"), 0.25)]),
            (
                "too many",
                vec![(id("a"), 0.25), (id("b"), 0.75), (id("c"), 0.0)],
            ),
            ("another node", vec![(id("a"), 0.25), (id("c"), 0.75)]),
            ("NaN", vec![(id("a"), f64::NAN), (id("b"), 0.75)]),
            ("infinite", vec![(id("a"), 0.25), (id("b"), f64::INFINITY)]),
            ("too far", vec![(id("a"), 0.25 + 1e-4), (id("b"), 0.75)]),
        ] {
            assert!(close_scores(&cpu, &gpu(scores)).is_err(), "{what}");
        }
    }

    #[test]
    fn exact_kernels_compare_ids_and_values() {
        let id = |s: &str| Arc::<str>::from(s);
        let cpu: BTreeMap<Arc<str>, u128> = [(id("a"), 0), (id("b"), 3)].into();
        assert_eq!(
            equal_values(&cpu, &[(id("a"), 0u32), (id("b"), 3)]),
            Ok(None)
        );
        assert!(equal_values(&cpu, &[(id("a"), 0u32)]).is_err());
        assert!(equal_values(&cpu, &[(id("a"), 0u64), (id("b"), 4)]).is_err());
        assert!(equal_values(&cpu, &[(id("a"), 0u64), (id("c"), 3)]).is_err());
        let groups = vec![vec![id("a")], vec![id("b")]];
        assert_eq!(equal_components(&groups, &groups), Ok(None));
        assert!(equal_components(&groups, &groups[..1]).is_err());
        assert!(equal_components(&groups, &[vec![id("a"), id("b")]]).is_err());
    }

    fn parse(args: &[&str]) -> Result<(usize, usize), String> {
        parse_args(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn impossible_sizes_are_rejected_before_generating() {
        for args in [
            &["1", "1"][..],
            &["2", "3"],
            &["0", "0"],
            &["0"],
            &["1000", "999001"],
            &["x"],
            &["10", "-1"],
            &["1", "2", "3"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        assert_eq!(parse(&[]), Ok((1_000_000, 5_000_000)));
        assert_eq!(parse(&["1000"]), Ok((1000, 5000)));
        assert_eq!(parse(&["3"]), Ok((3, 6)), "capped at every pair");
        assert_eq!(parse(&["1"]), Ok((1, 0)));
        assert_eq!(parse(&["1", "0"]), Ok((1, 0)));
        assert_eq!(parse(&["2", "2"]), Ok((2, 2)));
        assert_eq!(parse(&["1000", "999000"]), Ok((1000, 999_000)));
    }

    #[test]
    fn generation_ends_with_distinct_arcs_at_any_density() {
        let mut state = 1u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            state >> 11
        };
        for (n, m) in [
            (1, 0),
            (2, 0),
            (2, 1),
            (2, 2),
            (5, 10),
            (5, 11),
            (5, 20),
            (40, 1_560),
            (300, 2_000),
        ] {
            let arcs = random_arcs(n, m, &mut next);
            assert_eq!(arcs.len(), m, "{n} {m}");
            let pairs: HashSet<(usize, usize)> = arcs.iter().map(|&(u, v, _)| (u, v)).collect();
            assert_eq!(pairs.len(), m, "distinct arcs for {n} {m}");
            assert!(
                arcs.iter()
                    .all(|&(u, v, w)| u != v && u < n && v < n && (1..=100).contains(&w))
            );
        }
    }
}
