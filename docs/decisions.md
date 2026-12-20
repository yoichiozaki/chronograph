# Decision log

Short record of reversible decisions and their tradeoffs. Newest last.

1. **Names.** Python import name is `chronograph` (mandated). PyPI `chronograph` (1.0.1, 2021) and
   crates.io `chronograph` (0.1.2, 2025) belong to unrelated projects (checked 2026-12-20), so the
   local Python distribution is `chronograph-vg` and the crates are `chronograph-core`,
   `chronograph-python`, `chronograph-bench` and `chronograph-ext-example` (all unpublished,
   `publish = false`). A public name is still an open owner decision.
2. **Toolchain.** Rust pinned to 1.100.1 via `rust-toolchain.toml`. MSRV of `chronograph-core` is
   1.88 (let-chains); it was first declared as 1.85 and corrected before CI verified it. PyO3 0.30.1
   with `abi3-py311` produces one wheel per platform for CPython 3.11–3.13. maturin 1.16.0 sets
   `PYO3_BUILD_EXTENSION_MODULE`, so native `cargo test` builds link normally and no
   `extension-module` feature is needed.
3. **Windows without MSVC.** This workstation has Visual Studio Build Tools 2026 without the VC++
   workload or Windows SDK, and installing them needs administrator rights. Local builds therefore use
   the user-level `1.100.1-x86_64-pc-windows-gnu` host toolchain (selected per process with
   `RUSTUP_TOOLCHAIN`) plus MinGW-w64 binutils (`dlltool`, `as`) from an existing user-level install.
   `scripts/verify.py` applies this automatically. MSVC builds are exercised by CI on GitHub-hosted
   runners.
4. **Remote repository.** The original mandate forbids remote actions; the owner explicitly authorized
   a public GitHub repository (`yoichiozaki/chronograph`), pushes, issues and GitHub Pages in the
   session request. No package is published to PyPI or crates.io. The Pages deploy job is the only
   workflow job with write permissions (`pages: write`, `id-token: write`).
5. **License.** No license file existed. The licensing decision is left to the owner; no license is
   asserted in package metadata (tracked as a GitHub issue).
6. **Storage layout.** A hand-written persistent radix trie (fanout 32) of node entries with
   independently shared, ID-sorted adjacency buckets, instead of a generic persistent map crate.
   Tradeoff: more code to own, but pointer-level sharing can be asserted in tests, buckets give
   cache-friendly sorted iteration, and edits copy `O(log_32 N)` trie nodes plus the touched buckets.
   High-degree nodes pay `O(degree)` per edit of their bucket.
7. **Lineage-wide interning.** IDs map to handles once per lineage, so siblings agree on handles and
   diffs compare handles. Tradeoff: names introduced by dropped branches stay interned until the whole
   lineage is dropped.
8. **Determinism.** Buckets are sorted by ID bytes and heap ties break by ID, making static results
   independent of insertion order; string comparisons happen only on equal distances.
9. **Incremental eligibility per commit.** Any node/edge removal or weight increase on any commit of
   the path forces a full rebuild with a recorded reason, even if a later commit undoes it. Simpler to
   prove correct; costs rebuilds on non-monotone histories.
10. **Exact distances.** `u128` checked arithmetic, packed into 96-bit labels (valid because at most
    2³² − 1 IDs exist per lineage) to keep labels at 16 bytes.
11. **Connectivity without path compression.** Persistent union-find with union by size only, so
    queries never mutate shared structure; finds cost `O(log n)` links.
12. **Diff by delta composition.** Diffs never scan graphs; cost grows with the history between the
    two versions instead (no compaction in 0.1).
13. **Benchmark cohort definition.** The first `local` generator bounded tree subtrees only and
    realized ~6% affected distances on smoke because equal-cost ties spread improvements. The
    generator was changed (before any official run) to bound the *tight region* — the exact set of
    vertices whose distance drops when one distance drops by one. The predeclared target (≥90% of
    scenarios improve ≥1 and ≤1% of distances) was not changed.
14. **Peak RSS measurement** is done by the Python runner per child process (`GetProcessMemoryInfo`
    via ctypes on Windows, `wait4` on POSIX) so the Rust side needs no OS FFI; live-heap accounting
    uses a counting allocator confined to the benchmark binary.
15. **Benchmark harness as a separate Cargo workspace.** `crates/chronograph-bench` has its own
    `[workspace]` and `Cargo.lock` and builds into the shared `target/` directory. maturin rewrites
    the source distribution's workspace to the packaged crates only; with `locked = true`, any
    registry package used only by an omitted member (here `serde_json`) made `cargo metadata
    --locked` fail when installing from the sdist (observed in CI run 50627070631). Keeping the
    harness out of the root workspace keeps the shipped lockfile exact and `--locked` intact.
16. **Dijkstra kernel optimization after the first standard run.** The standard run
    (`standard-20261220`) showed branch→probe with a fresh build over the persistent structure (B)
    1.4–2.7× slower than with plain adjacency arrays (A) on the four connected workloads (paired A/B
    0.37–0.72; the Dijkstra phase alone 2.7–2.9× slower on `ring`). A temporary attribution probe (50,000 vertices, 300,000 arcs) put
    ~50% of a build in the `(u128, &str)` heap key (string tie-breaks) and ~25% in `u128`
    arithmetic; trie lookups and the label-trie construction were minor. Fix: cached per-lineage
    ID ranks for ties and `u64` keys when `bound × weight_bound` proves them safe (see
    `docs/algorithms.md`). The tie order and all results are unchanged; internal tests compare
    both tie orders and both widths. The incremental path never computes a rank table, so an
    incremental update gains no `O(n log n)` step. A per-update multiplicative hasher for the
    `touched` set was measured (0.5 ms saved per 50,000 inserts) and rejected as not worth the code.
    All methods were re-run with identical parameters; both runs are kept.
