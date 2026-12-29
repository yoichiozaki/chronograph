# GPU kernels

`crates/chronograph-gpu` runs graph kernels on GPUs through [wgpu](https://wgpu.rs), the Rust
implementation of WebGPU: Vulkan, DirectX 12 and Metal devices, and software Vulkan drivers such
as Mesa's lavapipe. The kernels are WGSL compute shaders; every result has the definition, the
output order and (except PageRank's floating-point rounding) the exact values of the CPU
function it replaces. When to take cuGraph instead:
[compared with other tools](alternatives.md#on-a-graphics-card).

```rust
use chronograph_core::{Graph, PageRankOptions};
use chronograph_gpu::Gpu;

let mut g = Graph::directed();
g.add_nodes(["a", "b", "c"])?;
g.add_edges([("a", "b", 2), ("b", "c", 3), ("c", "a", 1)])?;
let snapshot = g.commit("v1");

let gpu = Gpu::new()?;                    // opens the default adapter, compiles the kernels
let graph = gpu.upload(&snapshot)?;       // the adjacency goes to the device once
let hops = graph.bfs_levels("a")?;        // [("a", 0), ("b", 1), ("c", 2)]
let dist = graph.shortest_path_lengths("a")?;
let parts = graph.connected_components()?;
let ranks = graph.pagerank(PageRankOptions::default().with_tolerance(1e-6))?;
```

## Kernels

| `GpuGraph` method | Same result as | Values |
|---|---|---|
| `bfs_levels(source)` | `algorithms::single_source_shortest_path_length(s, source, false, None)` | exact hop counts |
| `shortest_path_lengths(source)` | `algorithms::single_source_shortest_path_length(s, source, true, None)` | exact integer distances |
| `connected_components()` | `algorithms::connected_components` (undirected) or `weakly_connected_components` (directed) | exact, same order |
| `pagerank(options)` | `pagerank(s, options)` | `f32` with exact incoming sums: L1 within `1e-5` of the CPU's `f64` scores in the tests (observed about `2e-7`) |

`Gpu` has the same four methods taking a snapshot, for one-off calls that upload and run at
once. Methods return `GpuError::Core` with the CPU library's errors (`NodeNotFound`,
`InvalidArgument`), so code can fall back to the CPU on `GpuError::Unsupported`,
`GpuError::NoAdapter` or `GpuError::Device`.

- **Breadth-first levels** are level-synchronous: each round, the vertices of the current level
  mark their unseen neighbors (`atomicMin`), and the host stops after a round that marked none.
- **Shortest paths** use frontier Bellman–Ford rounds with `atomicMin` relaxations; a vertex
  whose distance improves joins the next frontier. Distances are 32-bit on the device, so the
  graph is accepted only when a bound computed from the weights — the smaller of the total
  weight and `(n − 1)` times the largest weight, plus one largest weight — stays below
  `2^32 − 1`; then no addition can overflow and the result is exact.
- **Components** propagate the minimum label (a vertex index) along edges and shortcut label
  chains by pointer jumping. Labels only decrease and stay inside their component, so the fixed
  point labels each component with its smallest index — which is also how the CPU orders
  components.
- **PageRank** follows the CPU definition (LDBC Graphalytics: uniform start, teleport, dangling
  mass spread evenly) and its stopping rule (`max_iterations`, or an L1 change at most
  `tolerance`), pulling over incoming arcs, in four passes per iteration (contributions,
  dangling total, new ranks, L1 change) with workgroup tree reductions. Ranks and
  contributions are `f32`, but each vertex sums its incoming contributions in 64-bit fixed point
  (60 fractional bits): integer addition is exact and order-independent on every backend, so a
  hub with thousands of incoming arcs is as accurate as any other vertex (a sequential `f32` sum
  would drift by about `n · 2^-24` of its value over `n` arcs; terms below `2^-61` round to
  zero). The tests require an L1 difference of at most `1e-5` from the CPU's `f64` scores and
  observe about `2e-7` on random graphs of up to 1,500 nodes and `4e-8` on a 20,000-node star
  whose hub receives every arc, after 1 to 40 iterations. Tolerances below about `1e-6` are not
  reached, so the run then ends at `max_iterations` with `converged == false` (or earlier, at an
  exact `f32` fixed point).

Graphs upload the snapshot's cached compressed adjacency
([`algorithms::compressed_adjacency`](library.md#compressed-adjacency-rust)), the same arrays the
CPU library runs on, so preparing a graph costs one copy. Indexes are 32-bit: at most
`2^32 − 2` nodes and `2^32 − 1` adjacency entries, within the device's storage-buffer limit.
Graphs with more than 16,776,960 nodes dispatch two-dimensional grids (tested by lowering the
grid width).

## Performance

`cargo run --release --locked --manifest-path crates/chronograph-gpu/Cargo.toml --target-dir
target --example gpu_bench -- [nodes] [arcs]` builds a random directed graph (weights 1–100;
1,000,000 nodes and five arcs per node by default, arcs between distinct nodes and never
repeated, so at most `nodes × (nodes − 1)`: larger requests are rejected before any work) and
prints the best of three runs of each kernel. Every run is checked outside its timed region
before its time counts: each CPU run must repeat the first, the reference; every GPU result (an
untimed warm-up, the three runs on the uploaded graph and the three one-shot runs) must equal it
— for PageRank: the same node IDs in order, finite scores and an L1 difference of at most `1e-5`,
the largest of which is printed. An error or a mismatch prints no time and ends the program with
exit status 1, which fails the CI step that runs it.

Measured 2026-12-22 on an NVIDIA GeForce GTX 1650 (4 GiB, Vulkan, driver 610.88) against one
core of an Intel Core i7-12700K (the CPU functions are single-threaded), Windows 11, Rust 1.100.1
(`x86_64-pc-windows-gnu`), release build, while other builds shared the machine: a second run a
minute later gave CPU times within 25% and GPU times within 10% of these. "GPU" runs on an
uploaded graph; "one-shot" also copies the adjacency each time; both start from the cached
compressed adjacency (176.4 ms to build once for the large graph, shared with the CPU functions).

1,000,000 nodes, 5,000,000 arcs:

| Kernel | CPU ms | GPU ms | one-shot ms | Speedup | Check |
|---|---:|---:|---:|---:|---|
| BFS levels | 198.7 | 30.1 | 35.1 | 6.6× | equal |
| shortest paths | 885.2 | 51.5 | 78.9 | 17.2× | equal |
| weak components | 147.0 | 56.3 | 106.0 | 2.6× | equal |
| PageRank, 30 iterations | 968.3 | 156.1 | 176.4 | 6.2× | largest L1 difference 3.11e-7 |

20,000 nodes, 100,000 arcs:

| Kernel | CPU ms | GPU ms | one-shot ms | Speedup | Check |
|---|---:|---:|---:|---:|---|
| BFS levels | 1.3 | 1.4 | 1.4 | 0.98× | equal |
| shortest paths | 3.6 | 2.3 | 2.6 | 1.6× | equal |
| weak components | 1.0 | 0.8 | 1.3 | 1.2× | equal |
| PageRank, 30 iterations | 6.5 | 2.8 | 3.9 | 2.3× | largest L1 difference 2.64e-7 |

Every round ends with a one-word read-back (to test convergence), which costs about a
millisecond on this machine: small graphs gain little, large ones more. The CPU numbers include
building the functions' `BTreeMap` results; the GPU returns vectors in ID order. (An earlier run
on 2026-12-21, before every run was checked and before PageRank summed its incoming
contributions exactly, measured 7.3–26×; its CPU times were up to five times longer than in this
run, with the same machine and the same core code.)

## Testing and portability

`cargo test --locked --manifest-path crates/chronograph-gpu/Cargo.toml --target-dir target`
compares every kernel with the CPU library on random directed and undirected graphs with
isolated nodes, self-loops, zero weights and several components (1 to 20,000 nodes), at the
default grid width and with two-dimensional grids, plus the error cases, checks the vertex indexes
of the kernels at the ends of the largest grids against 64-bit arithmetic, and runs the unit tests
of the crate and of the benchmark's checks. The eight kernel tests (`tests/gpu.rs`) use a small
custom harness so that the result says what ran: with an adapter it prints the adapter (name,
backend, device type, driver) and runs them; without one it reports them as ignored (`0 passed;
0 failed; 8 ignored`), never as passed, and succeeds, unless `CHRONOGRAPH_REQUIRE_GPU=1` makes
that a failure; any other error opening the device fails them all. All but the check of the
vertex indexes passed on the GTX 1650 above through both Vulkan and DirectX 12
(`WGPU_BACKEND=dx12`), and the CI job "GPU kernels on software Vulkan (Mesa lavapipe)" runs all
eight with an adapter required. The quick verification profile runs them on whatever adapter the
machine has.

## Dependencies

The crate is a separate Cargo workspace with its own `Cargo.lock`, like the benchmark harness:
wgpu's dependency tree (110 packages for all platforms in the lockfile, all under permissive
licenses — MIT, Apache-2.0, Zlib, BSD-2-Clause, ISC, Unicode-3.0) never enters the core
packages, the Python wheels or the source distribution. Direct dependencies are pinned exactly
(`wgpu =31.0.1` with only the `std`, `wgsl`, `vulkan`, `dx12` and `metal` features, `pollster
=1.0.3`, `bytemuck =1.25.2`), and the lockfile was resolved to releases at least seven days old.
The crate itself forbids `unsafe` code.
