# Changelog

## 0.1.0 — unreleased

First implementation (not published to any package index).

- Persistent versioned graphs: directed/undirected simple graphs, isolated nodes, self-loops,
  exact `u64` weights, mutable workspaces, immutable snapshots, `O(1)` branching, normalized commit
  deltas, iterative drop of long histories.
- Structural diffs between any two versions of a lineage via path-delta composition.
- BFS, iterative DFS, Dijkstra with a deterministic tie policy, single-pair shortest paths.
- Persistent single-source shortest paths with incremental advancement for insertion/decrease-only
  histories and recorded rebuilds otherwise; distance diffs; work counters.
- Persistent union-find connectivity for undirected graphs with incremental unions.
- Public Rust extension surface (`IncrementalAlgorithm`, `Index`, `DeltaPath`) and an external
  example crate.
- Python bindings (PyO3 0.30, abi3 for CPython 3.11–3.13) with typing stubs, atomic batch imports
  and GIL release for long native work.
- Verification driver (`scripts/verify.py`), property campaign, stress subprocesses, mutation
  controls, benchmark harness and report generator, CI workflows, documentation site.
