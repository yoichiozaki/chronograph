# Changelog

All notable changes. The project follows [Semantic Versioning](https://semver.org/) as described
in [docs/stability.md](docs/stability.md).

## 0.2.0 — unreleased

### Added

- **Update policies.** `UpdatePolicy::Dynamic` (Python `policy="dynamic"`) repairs node and edge
  removals and weight increases incrementally for shortest paths (affected-region invalidation
  and re-seeding, rebuild with a reason when more than half of the reachable labels are affected)
  and for connectivity (bounded bidirectional reconnection search). The default stays
  `Conservative` (the 0.1 behaviour); `with_policy` switches an index in `O(1)`.
- **Reverse shortest paths** (`Direction::Reverse`, `direction="reverse"`): distances to a target.
- **Weak connectivity** of directed graphs (`weak=True`); `components()`, `component_size()`.
- Index exports: `distances()`, `tree()`, `reachable_count`; new stats `invalidated_labels`,
  `densified`, `removed_nodes`, `verified_removals`.
- **Merges and change sets:** `merge(ours, theirs)`, `Graph.apply_diff(diff)` (cherry-pick,
  revert) with three-way conflict detection (`MergeConflictError.conflicts`, Rust
  `Error::MergeConflict(Vec<Conflict>)`), `diff_since_common_ancestor`, a `Diff` constructor.
- **Lineage queries:** `Snapshot.history()`, `is_ancestor_of`, `common_ancestor`.
- **Structure algorithms:** `strongly_connected_components`, `topological_sort` (lexicographically
  smallest; `NotAcyclicError.cycle`), `minimum_spanning_forest` (unique by tie order).
- **Persistence:** canonical, versioned, checksummed snapshot encoding (`to_bytes`, `from_bytes`,
  [format v1](docs/format.md)), atomic `save` / `load`, pickling of snapshots and diffs,
  `copy` / `deepcopy` of immutable objects.
- **Batch edits:** `remove_nodes`, `remove_edges`, `set_weights` (atomic, first error in input
  order); `Snapshot.in_degree`.
- **Python:** exception hierarchy (`ChronographError` plus specific subclasses that keep the 0.1
  built-in bases), `from_edges`, `from_networkx`, `to_networkx`, `len()` / `in` / iteration on
  graphs and snapshots, precise stubs checked with `mypy.stubtest`.
- **Platforms:** CPython 3.14 and 3.15, free-threaded CPython 3.14t and 3.15t (the extension runs
  without the GIL), Linux arm64; wheel families `cp311-abi3`, `cp314-cp314t`, `cp315-abi3.abi3t`.
- Documentation: Python API reference, recipes, format specification, stability policy; every
  documentation example runs in the test suite.
- Verification and tooling: the property campaign covers dynamic updates, reverse indexes, weak
  connectivity, serialization and merges; 11 mutation controls (5 in 0.1); `mypy.stubtest` of the
  extension module; documentation examples and links are tested. Benchmarks take `--policy`
  (`scripts/bench.py`, `scripts/bench_python.py`), Python reports print a matched NetworkX
  comparison, and `bench_report.py --compare` adds before/after one-time costs.

### Changed

- `Graph` methods are serialized by an internal lock: concurrent calls from several threads no
  longer raise `RuntimeError: Already borrowed`.
- Faster bulk ingestion (single-lock ID resolution, radix-sort duplicate detection, counting-sort
  bucket planning): ingesting the standard benchmark graphs (50,000 nodes, 300,000 arcs) is
  1.8–2.0× faster than in 0.1 (directed `ring`: 93.7 → 46.9 ms; runs `standard-20261220-opt` →
  `standard-20261221` in [docs/performance.md](docs/performance.md)); through Python 142–145 →
  98 ms; at 1,000,000 nodes and 10,000,000 arcs 6.0 → 2.8–3.0 s.
- Large index updates continue on a dense working array and re-share unchanged label blocks: on
  the cohorts where one edit improves almost every distance, the incremental update went from
  1.6–2.3× to 1.1–1.2× slower than a fresh build (B/C 0.43–0.63 → 0.81–0.91).
- Error messages: `RequiresUndirected` no longer mentions connectivity only; `NodeNotFoundError`
  and `EdgeNotFoundError` print `node 'x' not found` instead of the bare key.

### Breaking

- Rust: `SsspStats` and `ConnectivityStats` are `#[non_exhaustive]` (they gained fields);
  `Error` gained variants (it already was `#[non_exhaustive]`).
- Python: exceptions are now subclasses of the 0.1 built-in classes (code catching `KeyError`,
  `ValueError` or `OverflowError` is unaffected); `repr()` of `Paths` and `Components` shows the
  policy and direction.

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
