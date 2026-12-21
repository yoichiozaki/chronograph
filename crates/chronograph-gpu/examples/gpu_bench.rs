//! CPU against GPU on a large random directed graph, with every result checked against the CPU:
//!
//! ```text
//! cargo run --release --locked --manifest-path crates/chronograph-gpu/Cargo.toml \
//!     --target-dir target --example gpu_bench -- [nodes] [arcs]
//! ```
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
    let args: Vec<usize> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("arguments are integers"))
        .collect();
    let n = args.first().copied().unwrap_or(1_000_000);
    let m = args.get(1).copied().unwrap_or(5_000_000);
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    let ids: Vec<String> = (0..n).map(|i| format!("{i:08}")).collect();
    let mut seen = HashSet::with_capacity(m);
    let mut arcs = Vec::with_capacity(m);
    while arcs.len() < m {
        let (u, v) = ((next() % n as u64) as usize, (next() % n as u64) as usize);
        if u != v && seen.insert((u, v)) {
            arcs.push((u, v, 1 + next() % 100));
        }
    }
    drop(seen);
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
