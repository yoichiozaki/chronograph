//! The GPU kernels against the CPU library on random graphs.
//!
//! A custom harness (`harness = false` in Cargo.toml) so that the result says what ran: with an
//! adapter, every test runs and the adapter is printed; without one, every test is reported as
//! ignored (never as passed), unless `CHRONOGRAPH_REQUIRE_GPU=1` (CI) makes that a failure. Any
//! other error opening the device fails. The summary line has libtest's format, which the
//! verification scripts count. Arguments: name filters, `--exact`, `--skip NAME`, `--list`;
//! libtest's other flags (`--nocapture`, `--test-threads`, `--quiet`, …) are accepted and
//! ignored (the tests run one after another on the one device).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use chronograph_core::algorithms as alg;
use chronograph_core::{Error, Graph, PageRankOptions, Snapshot};
use chronograph_gpu::{Gpu, GpuError};

/// Runs `f` at the default grid width and again with a grid width of 3, which turns every graph
/// of more than 768 nodes into a two-dimensional dispatch.
fn with_gpu(gpu: &mut Gpu, mut f: impl FnMut(&Gpu)) {
    gpu.set_grid_limit(u32::MAX);
    f(gpu);
    gpu.set_grid_limit(3);
    f(gpu);
    gpu.set_grid_limit(u32::MAX);
}

/// xorshift64*: deterministic graphs without a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A random graph with isolated nodes, self-loops, zero weights and several components; node
/// IDs whose byte order differs from their numeric order.
fn random_graph(seed: u64, directed: bool, n: usize, m: usize, max_weight: u64) -> Snapshot {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut g = Graph::new(directed);
    let ids: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    for _ in 0..m {
        let i = rng.below(n as u64) as usize;
        // Mostly nearby targets, so that random graphs keep several components.
        let span = (n as u64 / 4).max(1);
        let j = (i + rng.below(span) as usize) % n;
        let (u, v) = (&ids[i], &ids[j]);
        if !g.has_edge(u, v) {
            g.add_edge(u, v, rng.below(max_weight + 1)).unwrap();
        }
    }
    g.commit("random")
}

fn graphs() -> Vec<(String, Snapshot)> {
    let mut out = Vec::new();
    for seed in 0..6u64 {
        for directed in [false, true] {
            let n = [1, 2, 9, 40, 300, 1_500][seed as usize];
            let m = n * 2;
            out.push((
                format!("seed {seed} directed {directed} n {n}"),
                random_graph(seed, directed, n, m, 9),
            ));
        }
    }
    out
}

fn as_u128<T: Into<u128>>(v: Vec<(Arc<str>, T)>) -> Vec<(Arc<str>, u128)> {
    v.into_iter().map(|(id, x)| (id, x.into())).collect()
}

fn first(s: &Snapshot) -> Arc<str> {
    s.nodes()[0].clone()
}

fn bfs_levels_equal_cpu_hop_counts(gpu: &mut Gpu) {
    with_gpu(gpu, |gpu| {
        for (name, s) in graphs() {
            for source in [first(&s), s.nodes().last().unwrap().clone()] {
                let expected = alg::single_source_shortest_path_length(&s, &source, false, None)
                    .unwrap()
                    .into_iter()
                    .collect::<Vec<_>>();
                let got = as_u128(gpu.bfs_levels(&s, &source).unwrap());
                assert_eq!(got, expected, "{name}, source {source}");
            }
        }
    });
}

fn shortest_paths_equal_cpu_distances(gpu: &mut Gpu) {
    with_gpu(gpu, |gpu| {
        for (name, s) in graphs() {
            let source = first(&s);
            let expected = alg::single_source_shortest_path_length(&s, &source, true, None)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>();
            let got = as_u128(gpu.shortest_path_lengths(&s, &source).unwrap());
            assert_eq!(got, expected, "{name}");
        }
    });
}

fn components_equal_cpu_components(gpu: &mut Gpu) {
    with_gpu(gpu, |gpu| {
        for (name, s) in graphs() {
            let expected = if s.is_directed() {
                alg::weakly_connected_components(&s).unwrap()
            } else {
                alg::connected_components(&s).unwrap()
            };
            assert_eq!(gpu.connected_components(&s).unwrap(), expected, "{name}");
        }
    });
}

fn pagerank_matches_the_cpu_within_f32_precision(gpu: &mut Gpu) {
    with_gpu(gpu, |gpu| {
        for (name, s) in graphs() {
            for damping in [0.85, 0.5, 1.0, 0.0] {
                let options = PageRankOptions::default()
                    .with_damping(damping)
                    .with_tolerance(0.0)
                    .with_max_iterations(40);
                let cpu = chronograph_core::pagerank(&s, options).unwrap();
                let got = gpu.pagerank(&s, options).unwrap();
                assert_eq!(got.scores.len(), cpu.scores().len(), "{name}");
                let mut l1 = 0.0;
                for ((id, x), (cpu_id, y)) in got.scores.iter().zip(cpu.scores()) {
                    assert_eq!(id, cpu_id);
                    l1 += (x - y).abs();
                }
                assert!(l1 <= 1e-5, "{name}, damping {damping}: L1 {l1}");
                if !cpu.converged() {
                    // Without convergence in f64, f32 either runs every iteration or reaches an
                    // exact fixed point (zero change) earlier.
                    assert!(
                        got.iterations == 40 || (got.converged && got.last_change == 0.0),
                        "{name}: {got:?}"
                    );
                }
            }
        }
        // With a tolerance f32 can reach, the GPU stops like the CPU.
        let s = random_graph(7, true, 500, 2_000, 5);
        let options = PageRankOptions::default().with_tolerance(1e-5);
        let got = gpu.pagerank(&s, options).unwrap();
        assert!(got.converged && got.last_change <= 1e-5, "{got:?}");
        let cpu = chronograph_core::pagerank(&s, options).unwrap();
        assert!(got.iterations.abs_diff(cpu.iterations()) <= 1);
    });
}

fn pagerank_keeps_the_mass_of_a_high_in_degree_hub(gpu: &mut Gpu) {
    // Every vertex, the hub "0" included, has one arc to the hub: a sequential f32 sum over the
    // 20,000 incoming arcs of the hub drifts by about 1e-4 in a single iteration.
    let n = 20_000;
    let mut g = Graph::directed();
    let ids: Vec<String> = (0..n).map(|i| i.to_string()).collect();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    g.add_edges(ids.iter().map(|id| (id.as_str(), "0", 1)))
        .unwrap();
    let s = g.commit("star");
    with_gpu(gpu, |gpu| {
        for iterations in [1, 2, 10, 40] {
            let options = PageRankOptions::default()
                .with_tolerance(0.0)
                .with_max_iterations(iterations);
            let cpu = chronograph_core::pagerank(&s, options).unwrap();
            let got = gpu.pagerank(&s, options).unwrap();
            assert_eq!(got.scores.len(), n);
            let (mut l1, mut total) = (0.0, 0.0);
            for ((id, x), (cpu_id, y)) in got.scores.iter().zip(cpu.scores()) {
                assert_eq!(id, cpu_id);
                l1 += (x - y).abs();
                total += x;
            }
            let hub = (got.scores[0].1 - cpu.scores()[0].1).abs();
            assert!(l1 <= 1e-5, "{iterations} iterations: L1 {l1}");
            assert!(
                (total - 1.0).abs() <= 1e-5,
                "{iterations} iterations: mass {total}"
            );
            assert!(hub <= 1e-6, "{iterations} iterations: hub off by {hub}");
        }
    });
}

fn errors_match_the_cpu_and_limits_are_checked(gpu: &mut Gpu) {
    with_gpu(gpu, |gpu| {
        let s = random_graph(3, false, 20, 30, 4);
        assert!(matches!(
            gpu.bfs_levels(&s, "nope"),
            Err(GpuError::Core(Error::NodeNotFound(n))) if n == "nope"
        ));
        assert!(matches!(
            gpu.pagerank(&s, PageRankOptions::default().with_damping(1.5)),
            Err(GpuError::Core(Error::InvalidArgument(_)))
        ));
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edges([("a", "b", u64::MAX / 2), ("b", "c", 1)])
            .unwrap();
        let heavy = g.commit("heavy");
        assert!(matches!(
            gpu.shortest_path_lengths(&heavy, "a"),
            Err(GpuError::Unsupported(_))
        ));
        let empty = Graph::undirected().commit("empty");
        assert!(gpu.connected_components(&empty).unwrap().is_empty());
        assert!(
            gpu.pagerank(&empty, PageRankOptions::default())
                .unwrap()
                .scores
                .is_empty()
        );
        assert!(matches!(
            gpu.bfs_levels(&empty, "a"),
            Err(GpuError::Core(_))
        ));
    });
}

fn a_larger_graph_uses_many_workgroups(gpu: &mut Gpu) {
    let s = random_graph(11, true, 20_000, 80_000, 100);
    with_gpu(gpu, |gpu| {
        let source = first(&s);
        let expected = alg::single_source_shortest_path_length(&s, &source, true, None)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>();
        assert_eq!(
            as_u128(gpu.shortest_path_lengths(&s, &source).unwrap()),
            expected
        );
        assert_eq!(
            gpu.connected_components(&s).unwrap(),
            alg::weakly_connected_components(&s).unwrap()
        );
    });
}

/// Places of the grids of the largest graphs, whose buffers would not fit here: an invocation gets
/// the vertex that 64-bit arithmetic gives it, or none of the graph's when that is past the end.
fn spare_workgroups_of_the_largest_graphs_find_no_vertex(gpu: &mut Gpu) {
    let width = 65_535u32;
    // One node, the last size whose spare workgroups stay below 2^24, the next one, the largest.
    for n in [1, 4_294_901_760, 4_294_901_761, u32::MAX - 1] {
        let groups = n.div_ceil(256);
        let x = groups.min(width);
        let last = x * groups.div_ceil(x) - 1;
        // The ends of the grid, of the graph and of the indexes of 32 bits.
        let places: Vec<[u32; 4]> = [0, 1, groups - 1, groups, (1 << 24) - 1, 1 << 24, last]
            .into_iter()
            .filter(|&group| group <= last)
            .flat_map(|group| [0, 1, 253, 254, 255].map(|lid| [group % x, group / x, x, lid]))
            .collect();
        let got = gpu.vertices_at(&places).unwrap();
        for (&[wx, wy, x, lid], v) in places.iter().zip(got) {
            let wide = (u64::from(wy) * u64::from(x) + u64::from(wx)) * 256 + u64::from(lid);
            let expected = (wide < u64::from(n)).then_some(wide);
            let found = (v < n).then_some(u64::from(v));
            assert_eq!(
                found, expected,
                "{n} nodes, workgroup ({wx}, {wy}), local {lid}"
            );
        }
    }
}

/// A kernel test: it runs on the one device of the harness.
type Test = fn(&mut Gpu);

/// Every test, in the order they run.
const TESTS: &[(&str, Test)] = &[
    (
        "bfs_levels_equal_cpu_hop_counts",
        bfs_levels_equal_cpu_hop_counts,
    ),
    (
        "shortest_paths_equal_cpu_distances",
        shortest_paths_equal_cpu_distances,
    ),
    (
        "components_equal_cpu_components",
        components_equal_cpu_components,
    ),
    (
        "pagerank_matches_the_cpu_within_f32_precision",
        pagerank_matches_the_cpu_within_f32_precision,
    ),
    (
        "pagerank_keeps_the_mass_of_a_high_in_degree_hub",
        pagerank_keeps_the_mass_of_a_high_in_degree_hub,
    ),
    (
        "errors_match_the_cpu_and_limits_are_checked",
        errors_match_the_cpu_and_limits_are_checked,
    ),
    (
        "a_larger_graph_uses_many_workgroups",
        a_larger_graph_uses_many_workgroups,
    ),
    (
        "spare_workgroups_of_the_largest_graphs_find_no_vertex",
        spare_workgroups_of_the_largest_graphs_find_no_vertex,
    ),
];

/// libtest's summary line, which `scripts/verify.py` counts.
fn summary(failed: usize, passed: usize, ignored: usize, filtered: usize, start: Instant) {
    println!(
        "\ntest result: {}. {passed} passed; {failed} failed; {ignored} ignored; 0 measured; {filtered} filtered out; finished in {:.2}s\n",
        if failed == 0 { "ok" } else { "FAILED" },
        start.elapsed().as_secs_f64()
    );
}

fn main() -> ExitCode {
    let start = Instant::now();
    let (mut filters, mut skips, mut exact, mut list) = (Vec::new(), Vec::new(), false, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--exact" => exact = true,
            "--list" => list = true,
            "--skip" => skips.extend(args.next()),
            "--test-threads" | "--color" | "--format" | "--logfile" | "-Z" => {
                args.next();
            }
            flag if flag.starts_with('-') => {}
            filter => filters.push(filter.to_string()),
        }
    }
    let matches = |name: &str, pattern: &str| {
        if exact {
            name == pattern
        } else {
            name.contains(pattern)
        }
    };
    let selected: Vec<_> = TESTS
        .iter()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| matches(name, f)))
        .filter(|(name, _)| !skips.iter().any(|s| matches(name, s)))
        .collect();
    let filtered = TESTS.len() - selected.len();
    if list {
        for (name, _) in &selected {
            println!("{name}: test");
        }
        return ExitCode::SUCCESS;
    }
    println!("\nrunning {} tests", selected.len());
    let required = std::env::var("CHRONOGRAPH_REQUIRE_GPU").as_deref() == Ok("1");
    let mut gpu = match Gpu::new() {
        Ok(gpu) => gpu,
        // No adapter on this machine: nothing ran, so nothing passed.
        Err(GpuError::NoAdapter(e)) if !required => {
            for (name, _) in &selected {
                println!("test {name} ... ignored, no GPU adapter");
            }
            println!(
                "\nno GPU adapter ({e}); set CHRONOGRAPH_REQUIRE_GPU=1 to make this a failure"
            );
            summary(0, 0, selected.len(), filtered, start);
            return ExitCode::SUCCESS;
        }
        // A required adapter is missing, or the device failed to open: every test fails.
        Err(e) => {
            for (name, _) in &selected {
                println!("test {name} ... FAILED");
            }
            println!("\ncannot run the GPU tests: {e}");
            summary(selected.len(), 0, 0, filtered, start);
            return ExitCode::from(101);
        }
    };
    let a = gpu.adapter();
    println!(
        "GPU adapter: {} ({}, {}, driver {})",
        a.name, a.backend, a.device_type, a.driver
    );
    let mut failures = Vec::new();
    for (name, test) in &selected {
        let outcome = catch_unwind(AssertUnwindSafe(|| test(&mut gpu)));
        gpu.set_grid_limit(u32::MAX);
        if outcome.is_ok() {
            println!("test {name} ... ok");
        } else {
            println!("test {name} ... FAILED");
            failures.push(*name);
        }
    }
    if !failures.is_empty() {
        println!("\nfailures:");
        for name in &failures {
            println!("    {name}");
        }
    }
    summary(
        failures.len(),
        selected.len() - failures.len(),
        0,
        filtered,
        start,
    );
    if failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(101)
    }
}
