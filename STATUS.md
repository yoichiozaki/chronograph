# Chronograph delivery ledger
Evidence-backed status. Superseded results are marked *stale*. Raw logs live under ignored `build/evidence/`.

| Gate | State | Evidence | Next |
|---|---|---|---|
| G0 | PASS | See "G0 evidence" below | — |
| G1 | PASS | Rust slice + persistent storage; 16 internal tests incl. sharing/drop/atomicity; `what_if` example 9/6/13 | — |
| G2 | PASS | 14 static-algorithm + 9 diff integration tests vs independent oracles | — |
| G3 | PASS | 12 incremental-SSSP tests vs Bellman-Ford + fresh Dijkstra; counters tested on tiny graphs | Python binding of counters in G5 |
| G4 | PASS | 5 connectivity + 2 thread tests; public `IncrementalAlgorithm`/`Index`; external crate (2 tests); 5 doctests | — |
| G5 | PASS (local Windows-gnu + CI run 50623216515: Ubuntu/Windows-MSVC 3.11–3.13, macOS 3.13) | abi3 wheel; acceptance 8/8 + API 23/23 in fresh venvs outside the checkout; sdist install; mypy --strict | — |
| G6 | PASS | proptest campaign 1,000 directed + 1,000 undirected histories (≥20 successful edits each) vs model oracles; identities; stress subprocesses; 5/5 mutation controls caught | — |
| G7 | PENDING | — | Resource-aware benchmarks |
| G8 | PENDING | — | Packaging, CI and documentation |

Next command: `python scripts/verify.py --profile dist`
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
## G3 evidence (2026-12-20)
- `crates/chronograph-core/src/sssp.rs`: persistent labels `(distance, predecessor)` in a trie; incremental
  advance for insertion/decrease-only paths (seeding on strict improvement, propagation by relaxing all
  outgoing arcs in the target), rebuild with reason otherwise; correctness argument in the module docs.
- `cargo test -p chronograph-core --test incremental_sssp` → 12 passed:
  counters on tiny graphs (build/incremental/empty-commit/rebuild values asserted exactly), invalid targets
  (ancestor, sibling, foreign) without corruption and independent repeated `at`, a sibling pair kept alive
  across 100 generations (mixed incremental/rebuild, each vs Bellman-Ford), a 51-step jump with added
  nodes, reversed chain of new arcs, complete cascade (200 labels), non-improving shortcut and unreachable
  change (0 labels/scans/copies), near-global hub improvement, growth from unreachable with new zero-cost
  cycles (directed+undirected), non-monotone intermediate commit (conservative rebuild), source deletion
  (`SourceMissing`) and re-insertion (rebuild), **12,000-node graph with 201 edits inside an unreachable
  component: mode Incremental, scanned_edges=0, heap ops=0, copied_blocks=0, label trie fully shared**,
  local shortcut on a 20,000-node path (≤3 labels, ≤2 unshared leaves), 600 random history steps (directed
  and undirected) vs Bellman-Ford with witness validation and identical witnesses on replay.

## G4 evidence (2026-12-20)
- `connectivity.rs`: persistent union-find (union by size, no path compression; find `O(log n)` links ×
  `O(log_32 n)` trie reads), BFS-labelled builds, rebuild on removals.
- `tests/connectivity.rs` (5): acceptance-style modes/errors, loops/weights/isolated/redundant unions, 400
  random history steps vs model traversal (with incremental and rebuild steps), a 60-level chain of sibling
  branches with diverging unions, 4,096-node merge tree with find depth ≤ 12.
- `tests/threads.rs` (2): `Send + Sync` assertions; 8 threads branching from one snapshot, editing,
  advancing shared indexes and querying the shared parent concurrently; parent and siblings unchanged.
- Extension API (`extension.rs`): `IncrementalAlgorithm { build, advance }`, `Updated`, `DeltaPath`
  (per-commit and net changes), generic `Index<A>` with library-side lineage validation.
  `crates/chronograph-ext-example` (public API only): `SelfLoopCount` and `OutDegreeHistogram`, verified on
  two branches and deletions against fresh builds, plus a user algorithm whose error leaves graph,
  snapshots and the previous index intact, and an explicit rebuild request.
- `RUSTDOCFLAGS=-D warnings cargo doc --no-deps` clean; 5 doctests pass.
## G5 evidence (2026-12-20)
- Bindings: `crates/chronograph-python/src/lib.rs` (PyO3 0.30.1, `abi3-py311`); package `python/chronograph`
  with `__init__.py` docstring/re-exports, `_native.pyi` stubs (TypedDict stats), `py.typed`.
  Weight validation on the Python object before numeric extraction (bool/non-int → TypeError, negative →
  ValueError, > 2^64−1 → OverflowError); KeyError(id) / KeyError((u, v)); batches consumed before the graph is
  borrowed (generator errors and re-entrant generators cannot corrupt state); interpreter detached for
  traversals, SSSP/connectivity builds and `at`, diffs and bulk edge application after cloning native handles.
- `python scripts/verify.py --profile dist` → PASS (33 steps):
  `build/evidence/dist-20261220T120638Z/summary.json`. Isolated `uv build` (maturin 1.16.0) wheel
  `chronograph_vg-0.1.0-cp311-abi3-win_amd64.whl` and sdist; wheel contains only `chronograph/{__init__.py,
  _native.pyd,_native.pyi,py.typed}` + metadata (checked); for CPython 3.11.18, 3.12.16, 3.13.17: fresh venv
  under a temp path with spaces, provenance (`_native.__file__` inside `sys.prefix`), `python -I
  <abs>/acceptance/test_public.py` from outside the checkout → 8/8 OK, `tests/python/test_api.py` → 23/23 OK
  (incl. GIL-release proof, gc lifetimes, weakrefs, atomic batches, error mapping, repr, threads), examples
  `what_if.py` / `quickstart.py` / `typed_consumer.py`; `mypy --strict` on the typed consumer against the
  installed wheel → "Success: no issues found"; sdist installed from source → acceptance 8/8; external Cargo
  consumer outside the workspace → `Some(9) Some(6)`. SHA-256 sums in the evidence dir and `build/dist/SHA256SUMS`.
- Platform scope: Windows x86-64 with the windows-gnu Rust toolchain (MinGW-w64 binutils); MSVC, Linux and
  macOS builds are delegated to CI and are unverified until a run is observed.
## CI evidence
- Run 50623216515 (commit 477bcc1, 2026-12-20): all 11 jobs succeeded — native checks (quick profile,
  rustdoc `-D warnings`, doc tests, release-mode tests) on ubuntu-latest, windows-latest (MSVC) and
  macos-latest; MSRV job with Rust 1.88.0 (`chronograph-core` build + 16 lib tests); dist profile on
  ubuntu-latest and windows-latest × CPython 3.11/3.12/3.13 and macos-latest × 3.13 (each: isolated wheel
  + sdist, fresh venv outside checkout, acceptance 8/8, API tests 23/23, examples, mypy --strict, sdist
  install + acceptance, external Cargo consumer; 19/19 steps PASS). Logs inspected with
  `gh run view --log --job <id>`. This run predates the G6 test files.

## G6 evidence (2026-12-20)
- `tests/properties.rs` (proptest 1.12.0, shrinkable `History { branches: [Branch { parent, commits:
  [[Op]] }] }`, 7 op kinds incl. batches, weights 0..9 and 2^64−1, a 10-name space over 8 base nodes so
  many edits must fail). A model-only simulator decides every expected outcome; histories are filtered to
  ≥20 *successful* edits. Checks after every commit: content vs plain maps, failing-edit atomicity,
  SSSP vs Bellman-Ford (+ witness validity) advanced from the parent and jumped from the root,
  connectivity vs traversal, `A diff A` empty, reverse diff = inverse, insertion-only monotonicity and
  no component split; a pseudo-random retained ancestor/sibling is rechecked after each branch.
- Quick (PR) subset: 64 histories per test, fixed seeds 0xC0FFEE / 0xBEEF (part of `cargo test`).
- Full campaign: `CHRONOGRAPH_PROPTEST_CASES=1000 CHRONOGRAPH_PROPTEST_SEED=20261220 cargo test --release
  -p chronograph-core --test properties -- --nocapture` → PASS; directed: 1,000 histories, 70,459 edits
  (45,371 expected failures), 19,614 commits, 15,652 incremental + 2,695 rebuild advances; undirected:
  1,000 histories, 70,277 edits (45,676 expected failures), 19,575 commits, 15,424 incremental + 2,943
  rebuild advances; max depth 15 (log: `build/evidence/g6-full-campaign.log`).
- `commuting_edits_yield_equal_content` (disjoint edit sets in either order / commit split → equal content).
- `tests/stress.rs`: the test binary re-executes itself; release run: `CHILD OK 1000000 commits`
  (deep-history drop on a 256 KiB stack) and `CHILD OK 100000-vertex chain` (DFS/BFS/witness on a 256 KiB
  stack).
- `python scripts/mutation_controls.py` → PASS (`build/evidence/mutation-controls-20261220T121923Z/`):
  in a disposable copy, 5/5 mutants caught by their named tests in `tests/controls.rs` — wrong undirected
  orientation → `undirected_insertion_seeds_both_orientations`; skipped decrease propagation →
  `weight_decrease_propagates_to_descendants`; misreported rebuild → `deletion_is_reported_as_rebuild`;
  shared sibling state (depth-keyed cache) → `sibling_results_are_independent`; stale union after deletion
  → `edge_deletion_rebuilds_components`. The quick property campaign also failed on mutant 2 and wrote
  minimized reports (seed, replay command, parent selectors, expected vs actual); both reductions are
  promoted as `regression_reduction_propagation_{directed,undirected}` and verified to fail on the mutant.
  The original checkout is never modified.