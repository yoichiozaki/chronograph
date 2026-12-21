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
//! adjacency, whose one-time build is reported separately.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chronograph_core::algorithms as alg;
use chronograph_core::{Graph, PageRankOptions};
use chronograph_gpu::Gpu;

fn best<T>(mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut fastest = Duration::MAX;
    let mut last = None;
    for _ in 0..3 {
        let start = Instant::now();
        let out = f();
        fastest = fastest.min(start.elapsed());
        last = Some(out);
    }
    (fastest, last.expect("three runs"))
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

fn report(name: &str, cpu: Duration, gpu: Duration, once: Duration, check: &str) {
    println!(
        "| {name} | {:.1} | {:.1} | {:.1} | {:.2}x | {check} |",
        ms(cpu),
        ms(gpu),
        ms(once),
        cpu.as_secs_f64() / gpu.as_secs_f64()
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

    let (cpu_t, cpu) = best(|| alg::single_source_shortest_path_length(&s, source, false, None));
    graph.bfs_levels(source)?;
    let (gpu_t, got) = best(|| graph.bfs_levels(source));
    let (once_t, _) = best(|| gpu.bfs_levels(&s, source));
    let equal = cpu?
        .into_iter()
        .map(|(k, v)| (k, v as u64))
        .collect::<Vec<_>>()
        == got?
            .into_iter()
            .map(|(k, v)| (k, u64::from(v)))
            .collect::<Vec<_>>();
    report(
        "BFS levels",
        cpu_t,
        gpu_t,
        once_t,
        if equal { "equal" } else { "DIFFERENT" },
    );

    let (cpu_t, cpu) = best(|| alg::single_source_shortest_path_length(&s, source, true, None));
    graph.shortest_path_lengths(source)?;
    let (gpu_t, got) = best(|| graph.shortest_path_lengths(source));
    let (once_t, _) = best(|| gpu.shortest_path_lengths(&s, source));
    let equal = cpu?
        .into_iter()
        .map(|(k, v)| (k, v as u64))
        .collect::<Vec<_>>()
        == got?;
    report(
        "shortest paths",
        cpu_t,
        gpu_t,
        once_t,
        if equal { "equal" } else { "DIFFERENT" },
    );

    let (cpu_t, cpu) = best(|| alg::weakly_connected_components(&s));
    graph.connected_components()?;
    let (gpu_t, got) = best(|| graph.connected_components());
    let (once_t, _) = best(|| gpu.connected_components(&s));
    let equal = cpu? == got?;
    report(
        "weak components",
        cpu_t,
        gpu_t,
        once_t,
        if equal { "equal" } else { "DIFFERENT" },
    );

    let options = PageRankOptions::default()
        .with_tolerance(0.0)
        .with_max_iterations(30);
    let (cpu_t, cpu) = best(|| chronograph_core::pagerank(&s, options));
    graph.pagerank(options)?;
    let (gpu_t, got) = best(|| graph.pagerank(options));
    let (once_t, _) = best(|| gpu.pagerank(&s, options));
    let (cpu, got) = (cpu?, got?);
    let l1: f64 = cpu
        .scores()
        .iter()
        .zip(&got.scores)
        .map(|((_, x), (_, y))| (x - y).abs())
        .sum();
    report(
        "PageRank, 30 iterations",
        cpu_t,
        gpu_t,
        once_t,
        &format!("L1 difference {l1:.2e}"),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
