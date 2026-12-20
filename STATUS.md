# Chronograph delivery ledger
Evidence-backed status. Superseded results are marked *stale*. Raw logs live under ignored `build/evidence/`.

| Gate | State | Evidence | Next |
|---|---|---|---|
| G0 | PASS | See "G0 evidence" below | — |
| G1 | PASS | Rust slice + persistent storage; 16 internal tests incl. sharing/drop/atomicity; `what_if` example 9/6/13 | — |
| G2 | PASS | 14 static-algorithm + 9 diff integration tests vs independent oracles | — |
| G3 | PENDING | — | Incremental shortest paths |
| G4 | PENDING | — | Connectivity and extension API |
| G5 | PENDING | — | Python wheel |
| G6 | PENDING | — | Differential testing and regression |
| G7 | PENDING | — | Resource-aware benchmarks |
| G8 | PENDING | — | Packaging, CI and documentation |

Next command: `cargo test -p chronograph-core --locked` (G3 incremental SSSP campaign)
Outstanding blockers: MSVC C++ build tools absent locally (admin needed) — mitigated with the user-level
windows-gnu toolchain; MSVC coverage must come from CI.

## Environment (captured 2026-12-20, `build/evidence/g0/environment.json`)
- Windows 11 Home 10.0.26300, i7-12700K (20 logical CPUs), 31.7 GB RAM, ~213 GB free disk.
- rustup 1.29.4; pinned rustc/cargo 1.100.1 (`rust-toolchain.toml`); local host toolchain
  `1.100.1-x86_64-pc-windows-gnu` (MSVC VC++ workload missing). MinGW-w64 GCC 11.1.0 binutils from
  `~/.choosenim/toolchains/mingw64/bin` provide `dlltool`/`as` for PyO3 raw-dylib.
- uv 0.14.0; CPython 3.11.18, 3.12.16 (uv-managed), 3.13.17.
- PyO3 0.30.1 (abi3-py311), maturin 1.16.0 (isolated build env via `uv build`).

## G0 evidence (2026-12-20)
- `python acceptance/test_public.py --oracle-only` → Ran 2 tests, OK.
- Isolated venv (`uv venv`, CPython 3.13.17, outside repo):
  `python -I <abs>/acceptance/test_public.py` → `ModuleNotFoundError: No module named 'chronograph'`
  (exit 1); `importlib.util.find_spec('chronograph')` → None in both the isolated venv and the global
  interpreter (no foreign `chronograph` installed).
- `cargo test --locked` (gnu toolchain) → 1 passed.
- `uv build --wheel` → `chronograph_vg-0.1.0-cp311-abi3-win_amd64.whl`; installed into fresh venvs for
  3.11.18 / 3.12.16 / 3.13.17 under a temp path containing spaces; `chronograph._native.__file__` lies
  inside each venv's `sys.prefix` (provenance check). Acceptance against the skeleton wheel: 8 tests,
  6 errors (API not implemented yet) — expected at G0.
- `python scripts/verify.py --profile quick` → PASS (fmt, clippy -D warnings, cargo test 1 passed,
  oracle 2 tests). Evidence: `build/evidence/quick-20261220T113246Z/summary.json`.
- Name collision check: PyPI `chronograph` and crates.io `chronograph` exist (unrelated) → see
  `docs/decisions.md`.

## G1 evidence (2026-12-20)
- Storage: persistent radix trie (fanout 32, path copying) of node entries with independently shared,
  ID-sorted adjacency buckets (`crates/chronograph-core/src/pvec.rs`, `graph.rs`); lineage-global
  append-only symbol table (`symbols.rs`); per-commit normalized deltas in a metadata chain that never
  references ancestor graph states (`version.rs`), dropped iteratively.
- `cargo test -p chronograph-core --locked` → 16 internal tests pass, including:
  `single_sparse_edit_shares_unrelated_leaves_and_buckets` (20,000-node graph, one reweight: ≤2 leaves
  and exactly 2 buckets unshared, ≤8 trie nodes copied, pointer identity of an untouched leaf/bucket),
  `branching_and_unchanged_commits_share_the_whole_trie` (root pointer identity, O(1) branch),
  `siblings_are_isolated_from_each_other_and_from_parent`, `snapshot_survives_owner_drop_and_metadata_is_released`
  and `dropping_a_branch_releases_its_versions_but_not_siblings` (weak references),
  `deep_history_drops_without_recursion` (200,001-commit chain), `failed_edits_leave_state_and_pending_changes_untouched`
  (12 failing single/batch edits, then the commit delta holds exactly the one successful change).
- `cargo run -p chronograph-core --example what_if` → Fukuoka 9 / 6 / 13; express `Incremental`, outage
  `Rebuild` with reason; parent unchanged (output captured in quick-profile logs).

## G2 evidence (2026-12-20)
- `tests/static_algorithms.rs` (14 tests): empty, singleton, disconnected, dense random (vs Bellman-Ford
  on plain maps in `tests/common`), sparse random with zero weights, DAG, self-loops/antiparallel arcs,
  zero-weight cycles (witnesses simple and exact), documented tie policy, Unicode (no normalization, UTF-8
  byte order), 2×(2^64−1) exact, 100,000-node chain DFS/BFS/witness without recursion, insertion-order
  independence (6 shuffled orders, single and bulk inserts), incident-edge cleanup without resurrection.
- `tests/diffs.rs` (9 tests): self diff empty, unrelated lineage rejected, sibling and inverse symmetry,
  multi-commit net effects, net-zero edits, remove/restore by final membership, canonical undirected
  output, read-only snapshots, 240 random version-tree steps reconstructing targets from diffs both ways,
  distance diffs incl. disconnection/reconnection and source/lineage mismatch.
- `python scripts/verify.py --profile quick` → PASS, 40 native tests:
  `build/evidence/quick-20261220T114919Z/summary.json`.
- Diff complexity: `O(P + K log K)` (P = delta entries on both paths from the LCA, K = reported changes);
  no graph scan.