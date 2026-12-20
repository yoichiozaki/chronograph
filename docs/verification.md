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
(fresh wheel, installed API tests and acceptance); the smoke benchmark with report; line coverage
of the core (`cargo llvm-cov`, threshold 90%); dependency advisories (`cargo audit --deny warnings`
on both lockfiles) and the license inventory (an SPDX expression passes when it can be satisfied
without a copyleft license, e.g. `MIT OR Apache-2.0 OR LGPL-2.1-or-later`). Coverage and
advisories are mandatory steps: a missing tool is reported as UNAVAILABLE and fails the profile.
The `x86_64-pc-windows-gnu` Rust toolchain ships no profiler runtime, so on a Windows host without
the MSVC tools coverage is UNAVAILABLE and the profile cannot pass locally; the CI job `full
profile` runs the whole profile on Linux. The wheel has no Python runtime dependencies, so there is
no Python advisory scan; development tools are pinned in `requirements-dev.txt`.

**dist** — builds the wheel and the source distribution in isolated environments (`uv build`,
maturin 1.16.0), checks packed files and metadata (only `chronograph/` and the extension; no
instruction files, tests, benchmarks or evidence), then for each CPython version: fresh venv under a
temporary path containing spaces, wheel install, provenance check (the loaded native module lives in
that venv), `python -I <absolute path>/acceptance/test_public.py` from outside the checkout, the
Python API tests, the examples (`what_if.py`, `quickstart.py`, `typed_consumer.py`), `mypy
--strict` on the typed consumer against the installed wheel, an install from the sdist (compiles
the extension) followed by acceptance, and an external Cargo project that depends on
`chronograph-core`. SHA-256 sums of the artifacts are written next to the evidence and to
`build/dist/SHA256SUMS`.

**bench** — the smoke and standard benchmark profiles (`scripts/bench.py`) and their reports
(`scripts/bench_report.py`); `--with-target` adds the stretch profile when resources allow.

## Test inventory

| Layer | Location | What it proves |
|---|---|---|
| Internal unit tests | `crates/chronograph-core/src/{pvec,symbols,tests}.rs` | trie path copying and pointer sharing, interning, sibling isolation, O(1) branching, drop of long histories, atomic failed edits |
| Static algorithms | `tests/static_algorithms.rs` | BFS/DFS/Dijkstra vs Bellman-Ford and reference traversals on plain maps; tie policy; Unicode; insertion-order independence; 100,000-node chain |
| Diffs | `tests/diffs.rs` | sibling/ancestor/reverse diffs, net-zero edits, target reconstruction from diffs, distance diffs |
| Incremental SSSP | `tests/incremental_sssp.rs` | counters on tiny graphs, every scenario listed in the build contract, 12,000-node unreachable-component case (no scan, no rebuild), random histories |
| Connectivity, threads | `tests/connectivity.rs`, `tests/threads.rs` | union-find vs traversal, sibling chains, concurrent branches and queries, `Send + Sync` |
| Properties | `tests/properties.rs` | proptest version trees vs model oracles, identities, commuting edits; quick subset in every run, 1,000 + 1,000 histories in `full` |
| Controls | `tests/controls.rs` + `scripts/mutation_controls.py` | five deliberate mutants, each caught by a named test |
| Stress | `tests/stress.rs` | 1,000,000-commit drop and 100,000-vertex chain traversals on 256 KiB stacks in child processes |
| External algorithm | `crates/chronograph-ext-example/tests` | public extension API on branches and deletions; failing user algorithm |
| Python | `tests/python/test_api.py`, `acceptance/test_public.py` | the installed package: errors, batches, lifetimes, GIL release, typing-facing API; the independent acceptance contract |

No test compares the library only with itself: oracles are Bellman-Ford, plain-map models,
reference traversals and an independent union-find, all in test code.

## Property campaign

`tests/properties.rs` generates shrinkable histories (`Branch { parent, commits: [[Op]] }` with
seven edit kinds, weights including 2⁶⁴ − 1, and a name space larger than the node set so that many
edits must fail). A model-only simulator decides every expected outcome; histories are filtered to
at least 20 successful edits. After every commit the campaign checks content, atomicity of failing
edits, distances and witnesses (advanced from the parent and jumped from the root), connectivity,
`A diff A = ∅`, inverse diffs, monotonicity under insertions and the absence of component splits,
and it rechecks a retained ancestor or sibling after each branch.

```bash
cargo test -p chronograph-core --test properties                                   # quick: 64 + 64, fixed seeds
CHRONOGRAPH_PROPTEST_CASES=1000 CHRONOGRAPH_PROPTEST_SEED=20261220 \
  cargo test --release -p chronograph-core --test properties -- --nocapture         # full campaign
```

A failure writes the seed, a replay command, the minimized history (with parent selectors) and the
expected/actual discrepancy to `build/evidence/proptest-failures/` (ignored by git). Reductions found
against a mutant are promoted as `regression_reduction_*` tests.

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

It also runs the quick property campaign against one mutant and checks that the campaign fails and
writes minimized reports, and that the promoted reductions fail on that mutant.

## Continuous integration

`.github/workflows/ci.yml` (read-only token, actions pinned by commit SHA) runs on every push and
pull request: the quick profile, rustdoc and doc tests and release-mode tests on Ubuntu, Windows
(MSVC) and macOS; the complete full profile on Ubuntu (property campaign, mutation controls, FFI
pass, smoke benchmark, line coverage, advisories; `cargo-llvm-cov` 0.9.4 and `cargo-audit` 0.23.0
are installed from their release archives after a SHA-256 check); an MSRV job (Rust 1.88.0,
`chronograph-core`); and the dist profile on Ubuntu and Windows for CPython 3.11, 3.12 and 3.13 and
on macOS for 3.13. Evidence directories are uploaded as workflow artifacts. The long benchmark
study is not part of pull-request checks (`.github/workflows/bench.yml` runs only on manual
dispatch). Observed runs are recorded in [`STATUS.md`](../STATUS.md); a platform is only reported
as verified after a run was observed.
