# Verification

Everything the project claims is backed by a command you can rerun. `scripts/verify.py` drives
the checks and writes machine-readable evidence (commands, exit codes, test counts, durations and
a source fingerprint that includes uncommitted files) to `build/evidence/<profile>-<timestamp>/`.
A profile exits nonzero when a mandatory step fails, errors, times out or cannot run because a tool
is missing; a missing tool is never reported as a pass.

| POSIX | PowerShell |
|---|---|
| `python3 scripts/verify.py --profile quick` | `python scripts\verify.py --profile quick` |
| `python3 scripts/verify.py --profile full` | `python scripts\verify.py --profile full` |
| `python3 scripts/verify.py --profile dist` | `python scripts\verify.py --profile dist` |
| `python3 scripts/verify.py --profile bench` | `python scripts\verify.py --profile bench` |

## Profiles

Scratch directories (fresh virtual environments, built artifacts, the disposable copy used by the
mutation controls) are created under the system temporary directory with names containing spaces
and are deleted when the profile ends; set `CHRONOGRAPH_KEEP_TEMP=1` to keep them for inspection.
Logs and summaries always stay under `build/evidence/`.

**quick** — `cargo fmt --check`; `cargo clippy --workspace --all-targets -D warnings`; native tests
(`cargo test --locked`, including the quick property subset); the same fmt/clippy/test trio for the
benchmark harness, which is a separate Cargo workspace (`crates/chronograph-bench`, own `Cargo.lock`,
so its output-only `serde_json` dependency never enters the lockfile shipped in the source
distribution); the Rust Tokyo example; `ruff check` and `ruff format --check` (pinned in
`requirements-dev.txt`); the acceptance oracle.

**full** — quick plus: release-mode tests (deep-history and long-chain stress in subprocesses at
full size); rustdoc with `-D warnings` and doc tests; the full property campaign (1,000 directed
and 1,000 undirected histories); mutation controls (`scripts/mutation_controls.py`); an FFI pass
(fresh wheel, installed acceptance and the whole Python test suite); the smoke benchmark with
report; line coverage of the core (`cargo llvm-cov`, threshold 90%); dependency advisories
(`cargo audit --deny warnings` on both lockfiles) and the license inventory (an SPDX expression
passes when it can be satisfied without a copyleft license, e.g. `MIT OR Apache-2.0 OR
LGPL-2.1-or-later`). Coverage and advisories are mandatory steps: a missing tool is reported as
UNAVAILABLE and fails the profile. The `x86_64-pc-windows-gnu` Rust toolchain ships no profiler
runtime, so on a Windows host without the MSVC tools coverage is UNAVAILABLE and the profile cannot
pass locally; the CI job `full profile` runs the whole profile on Linux. The wheel has no Python
runtime dependencies, so there is no Python advisory scan; development and test tools are pinned in
`requirements-dev.txt` and `requirements-test.txt`.

**dist** — for every requested CPython version (default: 3.11–3.15, 3.14t and 3.15t) the profile
builds, in isolated environments (`uv build`, maturin 1.16.0), the wheel family an installer would
pick for that interpreter — `cp311-abi3` (built with CPython 3.11), `cp314-cp314t` or
`cp315-abi3.abi3t` (built with free-threaded 3.15) — and the source distribution, and checks tags,
packed files and metadata (only `chronograph/` and the extension; no instruction files, tests,
benchmarks or evidence). Then, per version: fresh venv under a temporary path containing spaces,
wheel install, provenance check (the loaded native module lives in that venv),
`python -I <absolute path>/acceptance/test_public.py` from outside the checkout, the examples
(`what_if.py`, `quickstart.py`, `typed_consumer.py`), installation of `requirements-test.txt`, the
whole Python test suite (`python -I -m unittest discover tests/python`, NetworkX required), and
`mypy.stubtest` comparing `_native.pyi` with the compiled module. Finally `mypy --strict` over the
examples and the Python tests against an installed wheel, an install from the sdist (compiles the
extension) followed by acceptance, and an external Cargo project that depends on
`chronograph-core`. SHA-256 sums of the artifacts are written next to the evidence and to
`build/dist/SHA256SUMS`.

**bench** — the smoke and standard benchmark profiles (`scripts/bench.py`) and their reports
(`scripts/bench_report.py`); `--with-target` adds the stretch profile when resources allow.

## Test inventory

| Layer | Location | What it proves |
|---|---|---|
| Internal unit tests | `crates/chronograph-core/src/{pvec,symbols,graph,tests}.rs` | trie path copying, dense conversion with sharing, interning, radix-sort duplicate detection, sibling isolation, O(1) branching, drop of long histories, atomic failed edits and batches, dense-vs-sparse label equivalence, every error's class and message |
| Static algorithms | `tests/static_algorithms.rs` | BFS/DFS/Dijkstra vs Bellman-Ford and reference traversals on plain maps; tie policy; Unicode; insertion-order independence; 100,000-node chain |
| Structure | `tests/structure.rs` | SCCs vs mutual reachability, smallest topological orders or real cycles, spanning forests vs Prim's total weight and uniqueness; SCCs of a 300,000-node graph without recursion |
| Diffs and lineage | `tests/diffs.rs`, `tests/lineage.rs` | sibling/ancestor/reverse diffs, net-zero edits, target reconstruction from diffs, distance diffs, history, ancestry, common ancestors |
| Incremental SSSP | `tests/incremental_sssp.rs` | counters on tiny graphs, every scenario of the build contract, 12,000-node unreachable-component case (no scan, no rebuild), random histories |
| Dynamic SSSP | `tests/dynamic_sssp.rs` | exact dynamic counters for a closure, raised non-tree arcs, the rebuild threshold, root removal, reverse indexes, disconnection, long chains of updates, random version trees (4 configurations × directed/undirected × 260 steps) vs Bellman-Ford with witnesses and determinism |
| Connectivity | `tests/connectivity.rs`, `tests/dynamic_connectivity.rs` | union-find vs traversal, sibling chains, weak connectivity, verified removals, disconnecting removals, budgets |
| Merges | `tests/merge.rs` | every conflict kind, atomicity, idempotence, cherry-pick and revert, malformed change sets, 800 random merges vs an independent three-way model |
| Serialization | `tests/serialization.rs` | the CRC-32 test vector, random round trips, canonical bytes, every truncation and single-bit flip, crafted inputs with valid checksums, 20,000 random inputs (no panic, no unbounded allocation) |
| Threads | `tests/threads.rs` | concurrent branches and queries, `Send + Sync` |
| Properties | `tests/properties.rs` | proptest version trees vs model oracles (see below); quick subset in every run, 1,000 + 1,000 histories in `full` |
| Controls | `tests/controls.rs` + `scripts/mutation_controls.py` | eleven deliberate mutants, each caught by a named test |
| Stress | `tests/stress.rs` | 1,000,000-commit drop and 100,000-vertex chain traversals on 256 KiB stacks in child processes |
| External algorithm | `crates/chronograph-ext-example/tests` | public extension API on branches and deletions; failing user algorithm |
| Python | `tests/python/test_*.py`, `acceptance/test_public.py` | the installed package: API and validation, exception classes and pickling, policies and directions with a pure-Python Dijkstra and union-find oracle over random histories, merges with a pure-Python three-way oracle, persistence and corruption, NetworkX interop with NetworkX as an independent oracle, threads (also free-threaded), every documentation example; the independent acceptance contract |

No test compares the library only with itself: oracles are Bellman-Ford, plain-map models,
reference traversals, an independent union-find, independent three-way merge models and NetworkX,
all in test code.

## Property campaign

`tests/properties.rs` generates shrinkable histories (`Branch { parent, commits: [[Op]] }` with ten
edit kinds — single and batch edits — weights including 2⁶⁴ − 1, and a name space larger than the
node set so that many edits must fail). A model-only simulator decides every expected outcome,
including the error kind of failing edits; histories are filtered to at least 20 successful
edits. After every commit the campaign checks:

- content and atomicity of failing edits;
- distances and witnesses of three indexes advanced along the branch — conservative forward,
  dynamic forward, dynamic reverse — and of the same three jumped directly from the root;
- connectivity (conservative for undirected lineages; dynamic, weak for directed ones);
- a canonical serialization round trip;
- `A diff A = ∅`, inverse diffs, monotonicity under insertions and the absence of component splits.

After each branch it rechecks a retained ancestor or sibling and merges the branch tip with it in
both directions, comparing the result (or the conflict) with an independent three-way model.

```bash
cargo test -p chronograph-core --test properties                                   # quick: 64 + 64, fixed seeds
CHRONOGRAPH_PROPTEST_CASES=1000 CHRONOGRAPH_PROPTEST_SEED=20261221 \
  cargo test --release -p chronograph-core --test properties -- --nocapture         # full campaign
```

A run of the full campaign with seed 20261221 (release build, Windows) checked 2,000
histories with 40,192 commits, 35,654 dynamic incremental repairs (225 dynamic rebuilds), 30,842
merges and 7,514 merge conflicts without a discrepancy. A failure writes the seed, a replay
command, the minimized history (with parent selectors) and the expected/actual discrepancy to
`build/evidence/proptest-failures/` (ignored by git). Reductions found against a mutant are
promoted as `regression_reduction_*` tests.

## Mutation controls

`python scripts/mutation_controls.py` copies the sources to a temporary directory (the checkout is
never modified), checks that the control tests pass there, then applies each mutant and requires its
named test to fail:

| Mutant | Caught by |
|---|---|
| undirected insertions seeded in one orientation only | `undirected_insertion_seeds_both_orientations` |
| settled vertices do not relax their arcs (skipped decrease propagation) | `weight_decrease_propagates_to_descendants` |
| a rebuild reported as incremental | `deletion_is_reported_as_rebuild` |
| index results cached by version depth (shared sibling state) | `sibling_results_are_independent` |
| connectivity keeps stale unions after deletions | `edge_deletion_rebuilds_components` |
| closure repairs only the head of a closed tree arc (subtree not invalidated) | `closure_invalidates_the_whole_subtree` |
| invalidated labels never restart from incoming arcs | `invalidated_labels_restart_from_incoming_arcs` |
| dense switch starts from an empty array (untouched labels lost) | `dense_switch_keeps_untouched_labels` |
| dynamic connectivity trusts every removal (no reconnection search) | `dynamic_connectivity_detects_a_disconnecting_removal` |
| merge drops edges left dangling by a removed node | `merge_detects_edges_left_dangling_by_a_removed_node` |
| merge treats changes already present as conflicts | `merge_accepts_changes_already_present` |

It also runs the quick property campaign against one mutant and checks that the campaign fails and
writes minimized reports, and that the promoted reductions fail on that mutant.

## Python-specific checks

- `mypy.stubtest` compares `python/chronograph/_native.pyi` with the compiled module on every tested
  interpreter (`scripts/stubtest-allowlist.txt` lists the typing-only aliases).
- `mypy --strict` checks the examples and the Python tests, which therefore also act as typed
  consumers of the stubs.
- Deprecation warnings: the test suite, the acceptance tests and the examples were run with
  `-W error::DeprecationWarning -W error::PendingDeprecationWarning -W error::ResourceWarning`
  (examples and acceptance with `-X dev -W error`) on CPython 3.11 and 3.15 without findings.
- Free-threaded builds: `test_threads.py` checks that importing the extension keeps the GIL
  disabled and stresses one shared `Graph` from eight threads.

## Continuous integration

`.github/workflows/ci.yml` (read-only token, actions pinned by commit SHA) runs on every push and
pull request: the quick profile, rustdoc and doc tests and release-mode tests on Ubuntu, Windows
(MSVC) and macOS; the complete full profile on Ubuntu (property campaign, mutation controls, FFI
pass, smoke benchmark, line coverage, advisories; `cargo-llvm-cov` 0.9.4 and `cargo-audit` 0.23.0
are installed from their release archives after a SHA-256 check); an MSRV job (Rust 1.88.0,
`chronograph-core`); and the dist profile for CPython 3.11, 3.12, 3.13, 3.14, 3.15, 3.14t and 3.15t
on Ubuntu and Windows, 3.11, 3.15 and 3.15t on macOS (arm64) and 3.15 on Ubuntu arm64. Evidence
directories are uploaded as workflow artifacts. The long benchmark study is not part of
pull-request checks (`.github/workflows/bench.yml` runs only on manual dispatch). Observed runs are
recorded in [`STATUS.md`](../STATUS.md); a platform is only reported as verified after a run was
observed.
