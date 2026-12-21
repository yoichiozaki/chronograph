//! The GPU kernels against the CPU library on random graphs. Without an adapter the tests are
//! skipped, unless `CHRONOGRAPH_REQUIRE_GPU=1` (CI) turns a missing adapter into a failure.

use std::sync::{Arc, Mutex, OnceLock};

use chronograph_core::algorithms as alg;
use chronograph_core::{Error, Graph, PageRankOptions, Snapshot};
use chronograph_gpu::{Gpu, GpuError};

fn device() -> Option<&'static Mutex<Gpu>> {
    static GPU: OnceLock<Option<Mutex<Gpu>>> = OnceLock::new();
    GPU.get_or_init(|| match Gpu::new() {
        Ok(gpu) => {
            eprintln!("GPU adapter: {:?}", gpu.adapter());
            Some(Mutex::new(gpu))
        }
        Err(e) => {
            assert!(
                std::env::var("CHRONOGRAPH_REQUIRE_GPU").as_deref() != Ok("1"),
                "CHRONOGRAPH_REQUIRE_GPU=1 but no GPU is available: {e}"
            );
            eprintln!("skipping GPU tests: {e}");
            None
        }
    })
    .as_ref()
}

/// Runs `f` with the shared device at the default grid width and again with a grid width of 3,
/// which turns every graph of more than 768 nodes into a two-dimensional dispatch.
fn with_gpu(mut f: impl FnMut(&Gpu)) {
    let Some(gpu) = device() else { return };
    let mut gpu = gpu.lock().unwrap_or_else(|e| e.into_inner());
    gpu.set_grid_limit(u32::MAX);
    f(&gpu);
    gpu.set_grid_limit(3);
    f(&gpu);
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

#[test]
fn bfs_levels_equal_cpu_hop_counts() {
    with_gpu(|gpu| {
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

#[test]
fn shortest_paths_equal_cpu_distances() {
    with_gpu(|gpu| {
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

#[test]
fn components_equal_cpu_components() {
    with_gpu(|gpu| {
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

#[test]
fn pagerank_matches_the_cpu_within_f32_precision() {
    with_gpu(|gpu| {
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

#[test]
fn pagerank_keeps_the_mass_of_a_high_in_degree_hub() {
    // Every vertex, the hub "0" included, has one arc to the hub: a sequential f32 sum over the
    // 20,000 incoming arcs of the hub drifts by about 1e-4 in a single iteration.
    let n = 20_000;
    let mut g = Graph::directed();
    let ids: Vec<String> = (0..n).map(|i| i.to_string()).collect();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    g.add_edges(ids.iter().map(|id| (id.as_str(), "0", 1)))
        .unwrap();
    let s = g.commit("star");
    with_gpu(|gpu| {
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

#[test]
fn errors_match_the_cpu_and_limits_are_checked() {
    with_gpu(|gpu| {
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

#[test]
fn a_larger_graph_uses_many_workgroups() {
    let s = random_graph(11, true, 20_000, 80_000, 100);
    with_gpu(|gpu| {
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
