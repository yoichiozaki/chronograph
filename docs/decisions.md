# Decision log

Short record of reversible decisions and their tradeoffs. Newest last. An entry keeps its number, by
which other pages refer to it; after a merge, `python scripts/decisions.py --sort` puts the entries in
order.

1. **Names.** Python import name is `chronograph` (mandated). PyPI `chronograph` (1.0.1, 2021) and
   crates.io `chronograph` (0.1.2, 2025) belong to unrelated projects (checked 2026-12-20), so the
   local Python distribution is `chronograph-vg` and the crates are `chronograph-core`,
   `chronograph-python`, `chronograph-bench`, `chronograph-ext-example` and `chronograph-wasm`
   (all unpublished, `publish = false`). The registry names were decided in 37.
2. **Toolchain.** Rust pinned to 1.100.1 via `rust-toolchain.toml`. MSRV of `chronograph-core` is
   1.88 (let-chains); it was first declared as 1.85 and corrected before CI verified it. PyO3 0.30.1
   with `abi3-py311` produces one wheel per platform for GIL-enabled CPython 3.11 and later (see 27
   for the 0.2 wheel families). maturin 1.16.0 sets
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
5. **License.** No license file existed, and the licensing decision was left to the owner, with no
   license asserted in package metadata. Superseded by 36.
6. **Storage layout.** A hand-written persistent radix trie (fanout 32) of node entries with
   independently shared, ID-sorted adjacency buckets, instead of a generic persistent map crate.
   Tradeoff: more code to own, but pointer-level sharing can be asserted in tests, buckets give
   cache-friendly sorted iteration, and edits copy `O(log_32 N)` trie nodes plus the touched buckets.
   High-degree nodes pay `O(degree)` per edit of their bucket. Refined by 63: leaves of 8 node
   entries, and long buckets in shared blocks.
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
    two versions instead (no history compaction; serializing and reloading a snapshot starts a fresh
    lineage when a long history must be cut).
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
17. **Dynamic updates are opt-in (0.2).** The independent acceptance contract requires deletions to
    report mode `rebuild` under the default settings, so the default `UpdatePolicy::Conservative`
    keeps the 0.1 behaviour exactly and `UpdatePolicy::Dynamic` (Python `policy="dynamic"`) enables
    incremental repair of removals and cost increases. Indexes inherit their policy through `at`;
    `with_policy` switches it in `O(1)`.
18. **Dynamic SSSP rebuild threshold.** The repair invalidates the shortest-path-tree region below
    raised arcs. When that region exceeds half of the reachable labels the update rebuilds (with a
    reason) because repairing would cost about a build plus persistence overhead. Small graphs in
    tests therefore need extra leaves to stay below half; the threshold is a constant, not a
    tuning knob.
19. **Dense working labels.** Updates that touch more than `max(4096, bound / 16)` labels continue on
    a dense array and convert back with `from_dense_sharing`, which reuses every unchanged trie
    leaf and branch. The threshold balances one `O(bound)` conversion against `O(h)` path copies per
    write; results are identical either way (tests force both representations). A sweep on the
    standard profile (method C, cohorts global/decrease/mixed, 3 processes per variant, divisors
    16, 8, 5 and 4, i.e. 4,096 to 12,500 labels) kept 16: larger thresholds shorten mid-sized
    updates (`hub` global, a median of 5,000 changed labels: 9–11% less index time) but lengthen the
    updates that change almost every label, which are already slower than a fresh build (`chain`
    global +4% / +12% / +17%, `grid` global +3% / +7% / +10%). The price is visible against 0.1,
    which had no dense switch: `hub` global went from B/C 5.7× to 4.9×.
20. **Dynamic connectivity by bounded reconnection search** instead of a fully dynamic structure
    (Holm–de Lichtenberg–Thorup): a persistent HDT forest would multiply memory per version and
    code size. A bidirectional BFS per removed edge with a shared budget of `max(1024, (bound + m)
    / 4)` adjacency entries keeps redundant-edge removals incremental and falls back to a rebuild
    (with a reason) when a removal disconnects a component or the search is too expensive.
21. **Python exception hierarchy in pure Python.** `chronograph._errors` defines `ChronographError`
    subclasses that also inherit the 0.1 built-in classes (`KeyError`, `ValueError`,
    `OverflowError`), so existing `except` clauses and the acceptance tests keep working. Details
    live in `args` (properties derive from them) so exceptions pickle and copy like built-ins; the
    extension imports the classes with `pyo3::import_exception!`. `TypeError` stays built-in.
22. **Content-only canonical serialization.** `to_bytes` stores directedness, message, nodes, edges
    and weights in a canonical, minimal-varint, CRC-32-checked layout ([format](format.md)); loading
    creates a new lineage because version IDs are process-local and ancestor states are not
    retained. Unknown format versions are rejected instead of guessed. CRC-32 detects accidents,
    not tampering. Snapshots pickle through this encoding; `Graph` and indexes do not pickle
    (indexes are cheap to rebuild and their sharing cannot be serialized meaningfully).
23. **Merges keep lineages trees.** `merge(ours, theirs)` commits theirs' changes since the lowest
    common ancestor (changed by 101) as an ordinary child of `ours` (single parent). A DAG of
    versions would break the descendant paths that `at()` and `diff` rely on; with single-parent
    merge commits, indexes on `ours` advance into merges incrementally. Conflicts follow the
    standard per-key three-way rule plus graph validity (dangling edges), are all reported at once,
    and nothing changes on failure.
24. **Batch error precedence.** Batches report the first problem in input order (for example, in
    `remove_edges` a missing endpoint, a missing edge or a repeat of an earlier pair, whichever
    occurs first). Duplicate detection uses a stable radix sort, so the rule costs no extra pass.
25. **Thread-safe `Graph` in Python.** In 0.1 a `Graph` was guarded only by PyO3's runtime borrow
    flags; on free-threaded CPython 3.14t, eight threads adding nodes to one `Graph` saw about 72%
    of the calls fail with `RuntimeError: Already borrowed` (measured before the change). 0.2 makes
    `Graph` a frozen pyclass around a mutex acquired with `lock_py_attached` (which detaches while
    waiting, so it cannot deadlock against the interpreter or a stop-the-world pause). The lock is
    never held while Python code runs (iterables are consumed first), so re-entrant reads from a
    generator still work.
26. **Free-threading support level.** The extension declares `gil_used = false` and the package
    uses the classifier `Free Threading :: 3 - Stable`: supported for production use, multithreaded
    use tested in CI, guarantees documented. `4 - Resilient` is not claimed: no ThreadSanitizer run
    exists.
27. **Wheel families (0.2).** `cp311-abi3` (built with CPython 3.11) serves GIL-enabled 3.11–3.14;
    free-threaded 3.14 has no Stable ABI and gets a version-specific `cp314-cp314t` wheel; PyO3's
    `abi3t-py315` feature produces one `cp315-abi3.abi3t` wheel for GIL-enabled and free-threaded
    3.15 and later. `scripts/verify.py` builds the family an installer would pick for each tested
    interpreter and runs the whole installed test suite with it.
28. **Pinned test-only dependency.** NetworkX is an independent oracle in the Python tests, pinned in
    `requirements-test.txt`: 3.7 for CPython ≥ 3.12 and 3.6.1 for 3.11 (3.7 requires 3.12, which
    the first CI run with 3.11 exposed). It is not a runtime dependency of the package.
29. **Executable documentation.** Every `python` block in the README and `docs/*.md` runs in the
    test suite (`tests/python/test_docs.py`), so examples cannot drift from the API.
30. **Research-driven scope (0.3).** New features were taken from a survey of recent graph
    research ([research](research.md)) only when they give exact, deterministic answers that an
    incremental update can reproduce exactly, with a rebuild fallback. Approximate dynamic
    algorithms (PageRank, k-cores) and order-dependent heuristics (Leiden) were rejected even when
    faster; PageRank and CDLP are deterministic batch computations instead.
31. **Order-based core maintenance.** The first 0.3 implementation used the traversal algorithm of
    Sarıyüce et al.; the index benchmark showed every insertion on the five workloads falling back
    to a rebuild at about 12× a fresh build, because most nodes shared one core number. It was
    replaced by the k-order of Zhang et al. (ICDE 2017), kept persistent as per-level doubly linked
    lists with `u64` gap labels. Tradeoff: 32-byte trie slots per node instead of 8 and more code, for
    `O(1)` updates in the common case. The k-order is an internal certificate, not an API.
32. **Budgets calibrated to measured costs.** Incremental work is charged in adjacency entries and
    compared with the size of the graph. Steps over persistent structures cost a few times a step
    of a fresh build over dense arrays (measured on the smoke profile), so SCC searches give up at a
    quarter of the graph, core maintenance at the size of the graph, triangles at twice and flow
    repairs at four times, each with a floor of 1,024 or 4,096 entries so that small graphs are
    not rebuilt for lack of budget (formulas in [semantics](semantics.md#work-budgets)); past the
    budget the index rebuilds with a reason. Dinic phases are not budgeted: an early version
    charged them too, and the benchmark showed updates that rebuilt after doing most of the work
    of a solve. Budgets change performance, never results.
33. **Cut reuse in max flow.** Insertion-only updates first search from the new residual arcs that
    leave the previous minimal cut. This keeps the previous flow (it stays maximum when the search
    misses the sink) instead of rerunning a residual search over the whole source side; the minimal
    cut is unique, so the result is still identical to a fresh build.
34. **Content digest.** SHA-256 over a canonical, domain-separated encoding that excludes the commit
    message, implemented without dependencies and verified against FIPS 180-4 vectors and Python's
    `hashlib`. A homomorphic hash that could be updated per change was rejected as harder to audit;
    the digest is computed once per snapshot and cached.
35. **Change-set composition is checked.** `Diff.then` refuses change sets that do not meet (an
    entry whose *before* differs from the previous *after*) instead of guessing, so composing
    unrelated diffs fails loudly; `directed` must be passed explicitly because change sets do not
    record the graph kind.
36. **License: MIT OR Apache-2.0.** The owner delegated the choice (2026-12-21, issue #1). The dual
    license is the Rust ecosystem's default: permissive and open to commercial use, with an explicit
    patent grant for those who take Apache-2.0 and MIT's brevity and GPLv2 compatibility for the
    others. Everything compiled into the wheels (the Rust standard library, PyO3, `libc`,
    `once_cell`, `portable-atomic`) is offered under the same pair, so the MIT notices suffice:
    `scripts/third_party_notices.py` writes them to `THIRD-PARTY-NOTICES.txt` from Cargo.lock and
    refuses any other license until it is reviewed, and the quick profile fails when the file is
    stale. The license is declared in every Cargo manifest and, per PEP 639, in `pyproject.toml`
    (`License-Expression` and the three files under `.dist-info/licenses/`, checked by the dist
    profile). Contributions are licensed inbound as outbound (README). Rejected: MIT alone (no patent
    grant), Apache-2.0 alone (incompatible with GPLv2-only projects) and copyleft licenses, which
    would restrict the commercial use the owner asked to support.
37. **Registry names.** The owner delegated the choice (2026-12-21, issue #2). The project name, the
    repository and the import name `chronograph` stay: the import name is part of the specification
    and of the acceptance contract. The registry names are `chronograph-vg` on PyPI ("versioned
    graph", already the local distribution name, so wheels, scripts and docs need no change) and
    `chronograph-core` on crates.io, the only crate meant for publication; `chronograph-python`
    (built by maturin), `chronograph-bench` and `chronograph-ext-example` stay `publish = false`.
    On 2026-12-21 both names were free; names are not reserved until the first upload, so the release
    checklist checks them again. Known clash: PyPI `chronograph` (a 2021 stopwatch library) installs
    the same top-level module, so the two cannot share an environment (README, FAQ). Renaming the
    project would avoid that, but would break the mandated import name, the repository and the site
    for a conflict that needs both packages in one environment. Rejected as well: `chronograph-vg`
    on crates.io, a more uniform brand that would rename the Rust crate (`chronograph_core` in every
    Rust example, the API documentation URL and the extension example) for little gain.
38. **A static algorithm library beside the indexes.** The owner asked for the static algorithms
    of a NetworkX-like library (the catalogue of nimnet) as a standard library. They live in a
    separate module that computes on one snapshot, not in the versioned API: a snapshot never
    changes, so each algorithm runs on a compressed adjacency view in ID order, built on first use
    (`O(n log n + m)`) and cached in the snapshot. Index order equals ID order, so the determinism
    policy (ties by ID) costs no string comparisons. Rejected: running every algorithm over the
    persistent trie (pointer chasing; a fresh Dijkstra there is already 1.5× slower than over
    arrays) and copying the graph per call (the cache amortizes it).
39. **NetworkX as oracle and parity target.** Names, parameters and definitions follow NetworkX;
    where its pure-Python implementation is deterministic the results are identical and the tests
    compare them exactly (Weisfeiler–Lehman hashes, planar embeddings, Kuratowski subgraphs,
    Kernighan–Lin, label propagation, triadic census, PageRank). Where NetworkX depends on hash or
    insertion order, randomness, NumPy, or has a bug, the library fixes a deterministic rule and
    [docs/library.md](library.md#deliberate-differences-from-networkx) lists the difference.
    Path-based functions use weights by default, strength-based ones do not; seeds default to 0
    and drive the library's own SplitMix64 generator.
40. **Exact exponential algorithms are bounded.** Hamiltonian paths (22 nodes), Held–Karp tours
    (16), exact treewidth and exact feedback arc sets (20 per component) raise `InvalidValueError`
    beyond their limit instead of running for hours or exhausting memory; heuristics with
    polynomial cost cover larger graphs.
41. **Non-goals revisited.** "All-pairs queries" and "randomized community detection" were
    non-goals of the incremental layer. The static library now offers all-pairs shortest paths and
    seeded (reproducible) Louvain, Leiden and label propagation; none of them is maintained
    incrementally, and incremental versions remain out of scope.
42. **Non-goals are scope, not impossibility (0.4).** The README's non-goals came from the 0.1
    mandate ("record as future ideas, do not delay G8"). The owner asked to implement whatever is
    feasible, so 0.4 adds them as opt-in features in dependency order, and the README now lists
    only real limits with their reasons. Every addition keeps the existing contracts (exact `u64`
    weights, no implicit parallel edges, 0.1 acceptance suite) intact.
43. **Attributes are a separate, typed property bag.** Nodes and edges get maps from string keys
    to JSON-like values (`bool`, `i64`, `f64`, string, list, map; at most 32 levels), stored as
    immutable shared maps beside the graph structure: a node's map in a second persistent trie,
    an edge's map in a per-endpoint bucket keyed like the adjacency. Weights stay exact integers
    and separate, so every index, bound and acceptance rule is unchanged; float or negative costs
    live in attributes. Equality is exact (floats by bit pattern; `1`, `1.0` and `true` differ)
    so diffs, merges and digests are deterministic. Rejected: arbitrary Python objects (not
    serializable, not comparable across processes) and making weights a variant of the attribute
    type (would weaken every index contract).
44. **No null attributes; diffs are complete.** Like property graphs (Neo4j, GQL), an attribute
    is either set to a non-null value or absent, so `None` in a diff, conflict or history always
    means *not set* and there is no third state; null stays allowed inside lists and maps.
    Removing a node or edge records the removal of each of its attributes, so `inverse()` and
    `apply_diff` restore attributes and merges detect modify/delete conflicts
    (`attributes_in_use`). Rejected: setting null to remove (silent removal on a typo) and diffs
    that omit attributes of removed elements (lossy inverses).
45. **Format version 2 only when needed.** Snapshots without attributes are still written as
    version 1, byte for byte, and their content digest is unchanged; version 2 appends two
    attribute sections and is written only when an attribute exists, and a version-2 file without
    attributes is invalid. So encodings stay canonical (one encoding per content), files of
    attribute-free graphs remain readable by 0.1–0.3, and `SNAPSHOT_FORMAT_VERSION` names the
    newest version the build reads and writes.
46. **Caller-supplied, monotone commit times.** Timestamps are optional `i64` values passed to
    `commit`; Chronograph never reads a clock, so results stay deterministic and replayable. A
    commit without a timestamp inherits its parent's time, and times may not decrease along a
    history, which makes `as_of(t)` a single walk up the parents. Timestamps are metadata like
    the commit message: serialized (format version 2 gains a flag bit and a field) but not part of
    the content digest. Rejected: wall-clock stamps (nondeterministic) and separate valid-time
    intervals per element (expressible with attributes and `time_window`).
47. **Ancestors are rebuilt, not retained.** Every delta stores before and after values, so undoing
    the commits after a version reproduces it exactly; `ancestor`, `parent` and `as_of` return that
    version itself (same ID and lineage), which therefore diffs, merges and moves indexes like the
    original. Cost is proportional to the changes undone and untouched storage is shared.
    Rejected: retaining every version's state (memory grows with history) and periodic
    checkpoints (no need while undo is proportional to the changes).
48. **Corrections append, never rewrite.** `rebase`, `amend` and `revert` create new commits;
    the original versions stay valid and diffable, which keeps indexes, snapshots held elsewhere
    and audit trails intact (a bitemporal reading: commit order is when a fact was recorded,
    timestamps are when it held). Replays reuse the three-way rule of `apply_diff` commit by
    commit, so a correction that interacts with a later change stops with `ReplayConflict` naming
    that commit instead of guessing. `amend` places the correction directly after the corrected
    version (so `as_of` sees it from that time on), which also makes the root correctable.
    Rejected: mutating stored deltas in place (breaks every existing snapshot and index) and
    silently dropping conflicting replays.
49. **Content-addressed commit IDs over whole histories.** A commit's ID is the SHA-256 of a
    canonical object holding its parent's ID, message, timestamp and net changes (the root holds
    its snapshot encoding), as in Git's object model. IDs are therefore equal for equal histories
    in every process, verify themselves on load (corruption and truncation cannot go unnoticed)
    and make deduplication and replication a matter of comparing names. Version IDs stay the
    cheap in-process identity; commit IDs are computed on demand and cached. Rejected: random
    UUIDs (no verification, no deduplication) and hashing content only (different histories with
    equal content must stay distinct).
50. **Repositories are files with compare-and-swap refs.** Objects are immutable files written
    ancestors first with temp-file, sync and rename; a ref is one small file changed only under an
    exclusively created lock file after checking its expected value. This needs no server, works
    across threads, processes and anything that shares a file system, makes every ref update
    linearizable and leaves only whole files after a crash. A stale lock (crashed writer) is
    reported with the lock's path instead of being broken automatically, because breaking a live
    writer's lock would lose its update. Rejected: an embedded database (a heavy dependency for a
    key-value store of immutable blobs) and OS advisory locks (`flock` semantics differ between
    platforms and network file systems).
51. **Two concurrency contracts: replay and serializable update.** `publish` keeps the
    merge-like contract of branches: a writer that lost the race replays its commits on the new
    tip with the three-way rule (like `git pull --rebase`), so disjoint changes combine and
    contradictions surface as `ReplayConflict`. Read-modify-write needs more (two increments of
    the same counter would agree and collapse), so `update` re-runs the caller's function on the
    new tip until its compare-and-swap succeeds — optimistic concurrency control, serializable
    per ref. Rejected: only one of the two (either lost increments or no automatic combination of
    independent edits) and pessimistic locks held across user code (deadlocks and stalls after
    crashes).
52. **Replication is fast-forward only.** `push`, `pull` and `clone_to` copy missing objects and
    move a ref only to a descendant of its current commit; divergence is resolved explicitly by a
    merge into the remote tip or a rebase onto it, then pushed again. A merge commit keeps a single
    parent (`ours`) as everywhere else in Chronograph, so the merged result is a fast-forward
    exactly when `ours` is the remote tip (changed by 97: a merge of the remote tip is one, too).
    Rejected: implicit merges during push (conflicts would
    surface on the remote side) and multi-parent commits (every history walk, `as_of` and index
    move relies on a single parent chain).
53. **Parallel edges are records on a projected edge.** A multigraph stores each pair's parallel
    edges as the attributes of one *projected* edge (key ↦ `{attrs, weight}` record) whose weight
    is the smallest parallel weight, and the single-edge editing methods refuse multigraphs. The
    adjacency every index and algorithm reads stays a simple graph with the multigraph path
    semantics (cheapest parallel edge), so none of the incremental indexes, bounds or acceptance
    rules change; and because records are attributes, versioning, diffs, histories,
    serialization, digests and repositories cover parallel edges for free. Change sets are applied
    at the record level, with the projected edges recomputed, which makes merges combine parallel
    edges key by key. Rejected: duplicate adjacency entries (every index assumes one arc per
    pair), aggregating into the weight only (loses per-edge data) and subdividing edges with hidden
    nodes (changes hop counts, degrees and triangles).
54. **A read-only openCypher subset, evaluated on snapshots.** Queries use the most widely known
    property-graph syntax (openCypher, the basis of ISO GQL) instead of a new language, restricted
    to what a versioned, immutable snapshot can answer: `MATCH`/`WHERE`/`RETURN` with
    aggregation, ordering and paging, but no updates (edits stay in the typed workspace API, so
    atomicity and validation rules have one home) and no `WITH`/`OPTIONAL MATCH`/`UNWIND` yet.
    Labels and relationship types map to conventional attributes (`label`, `labels`, `type`)
    because Chronograph has none of its own. The evaluator is a backtracking matcher over the
    cached adjacency that applies each `WHERE` conjunct as soon as its variables are bound,
    enforces relationship uniqueness per `MATCH`, and enumerates in ID order so results are
    deterministic. Rejected: SPARQL/Datalog (less familiar for property graphs), embedding a
    full Cypher engine (a large dependency without snapshot semantics) and a cost-based planner
    for now (patterns are small and deterministic order matters more).
55. **Incremental measures with explicit guarantees.** PageRank follows versions by maintaining
    an estimate with its exact residual and pushing residual mass (signed forward push, as in the
    dynamic PPR algorithm of Zhang, Lofgren and Goel 2016): every version change alters the
    residual only near the changed arcs, the uniform teleport and dangling terms are folded in
    exactly by one lazy rescaling, and the residual's L1 norm bounds the error, so the index can
    *prove* `‖x − π‖₁ ≤ tolerance` instead of hoping a warm-started iteration converged. Local
    measures need no algorithm-specific theory: a declared radius makes recomputing the balls
    around the changes exact. Both use persistent per-node vectors, so versions share storage.
    Rejected: warm-started power iteration (still `O(m)` per iteration and no locality),
    Monte-Carlo random-walk maintenance (randomized results) and incremental betweenness
    (exact incremental algorithms keep shortest-path data per source: at least quadratic memory).
56. **WebAssembly through a JSON protocol, not generated bindings.** The browser build compiles
    the unchanged core to `wasm32-unknown-unknown` in a separate crate (`chronograph-wasm`) with
    no dependencies and no imports, and exposes one request/response protocol over three exports
    instead of per-function bindings. One dispatcher keeps the surface (versions, queries, 162
    algorithms, 38 generators, indexes, serialization) usable from any WebAssembly host, makes
    every boundary check testable natively, and adds nothing to the supply chain or the
    third-party notices. Exactness across JavaScript is explicit: integers beyond 2^53 − 1 and
    non-finite floats travel as tagged values (`$int`, `$float`, escaped with `$map`), weights
    must be integer literals, and requests with unknown fields are errors. Objects live behind
    never-reused handles; an edit list builds a fresh workspace, so a failing edit commits
    nothing. Threads fall back to the calling thread (the library already guarantees identical
    results for any thread count). Rejected: `wasm-bindgen` (a dependency tree and generated JS
    glue for a few hundred functions), exposing the mutable workspace object (atomicity would
    depend on the host) and a WASI build (a file system for repositories, but no browser support).
57. **GPU kernels through wgpu, in their own workspace.** The GPU build uses WebGPU's native
    implementation (`wgpu`: Vulkan, DirectX 12, Metal, and software Vulkan for CI) rather than a
    vendor API, so one set of WGSL shaders runs on every vendor's GPUs and can be tested without
    one. It lives in a separate Cargo workspace (`crates/chronograph-gpu`, its own lockfile pinned
    to releases at least seven days old) so that a 110-package graphics stack never reaches the
    dependency-free core, the wheels or the source distribution. Kernels upload the CPU library's
    cached compressed adjacency (now public as `algorithms::compressed_adjacency`) and return the
    CPU functions' values and order: breadth-first levels, shortest paths, components and
    PageRank. The integer kernels are exact — 32-bit device distances are accepted only when a
    bound from the weights rules out overflow — while PageRank runs in `f32`, the only portable
    floating-point type in WGSL, and documents its measured agreement. Rejected: CUDA or ROCm
    (one vendor, no CI), `f64` shaders (an optional feature missing on many devices), running the
    incremental indexes on the GPU (their work is small and sequential by design) and
    approximating the integer results.
58. **Replication between machines over plain HTTP/1.1, built on the standard library.**
    `Repository.serve` and `RemoteRepository` carry the existing replication (`push`, `fetch`,
    `pull`, `clone_from`) between machines through a sealed `Remote` trait implemented by local
    and remote repositories, so both share one transfer algorithm and its checks: every object
    is verified against its ID and against the history the source listed, objects arrive
    ancestors first, and refs move only by fast-forward under the repository's lock files (a
    push that loses a race re-checks and reports `NotFastForward`, never a conflict). Transfers
    list histories in pages of growing size and move objects in batches, so a push or fetch
    takes a few requests (pushing 1,000 commits over the loopback costs about as much as between
    two directories, where a request per commit was 3.9 times slower). The client and server use
    only `std` (a small,
    bounded HTTP/1.1 subset with `Content-Length` bodies and `Expect: 100-continue`), which keeps
    the core dependency-free; the server bounds what an unauthenticated client can make it hold
    and checks the token before reading any body. TLS is left to proxies and tunnels. Rejected:
    an HTTP or TLS crate in the core (a dependency tree in every wheel), gRPC (code generation and
    a runtime), sharing repositories through network file systems only (no authentication, and
    lock files are unreliable on some of them), and sharding one graph across machines (every
    snapshot, index and algorithm assumes the whole graph in one address space).
59. **Near-global SSSP updates finish in the build's own loop (issue #5).** When one edit improved
    almost every distance, the incremental update was 1.1–1.2× slower than a fresh build (`chain`
    global 0.81×, `grid` global 0.86–0.90×, `chain` decrease 0.91×) although its deterministic work
    counters were no larger: on the first `chain` global scenario of the standard plans it pushed
    and popped 245,589 heap entries and scanned 286,933 arcs against 248,139 and 290,030 for the
    build. The cost was per operation: the first 4,096 *distinct* labels were path-copied (each
    strict improvement is a write, and `chain` rewrites a label about five times, so that prefix
    took about a fifth of the update), and the dense phase then ran its own loop through a label
    abstraction that tracked writes. Now the dense switch counts label *writes*, at `max(256, bound
    / 16)`, and hands the array and the pending heap to `algo::settle`, the loop a fresh build runs;
    the labels that changed are counted when the array is compared with the previous labels (those
    that differ, plus invalidated labels restored unchanged, which also stay shared). The update
    remains incremental, with the same relaxations in the same order, so results, witnesses and work
    counters (`copied_blocks` and `densified` aside) are unchanged and do not depend on when the
    switch happens (random histories force switches after 1 to 6 writes). Interleaved runs of the
    old and new benchmark binaries on the standard plans (4 rounds × 20 scenarios on a shared
    machine, indicative only) gave paired B/C of 0.81 → 1.01 (`chain` global), 0.91 → 1.09 (`chain`
    decrease), 0.90 → 0.99 (`grid` global), 1.28 → 1.47 (`ring` global) and 3.3 → 4.1 (`hub`
    global), with identical work counters in every scenario and the cells that stay path-copied
    within run-to-run noise. The floor moves from 4,096 to 256 because the conversion is cheap on
    small graphs; `bound / 16` stays: an in-process sweep put the break-even near `bound / 64`, but
    in the benchmark process the conversion costs more (fresh pages for the array), and at `bound /
    64` the `components` global updates (1,000–2,700 writes, right at the break-even) became 8–15%
    slower. Rejected: rebuilding past a label budget (the work before the switch is wasted, and a
    build settles every vertex while the update settles only those that change), predicting the
    region from subtree sizes (an extra pass and four bytes per label in every build, stale after
    incremental updates), and a draft of owned leaf copies instead of path copying for the sparse
    phase (replaying the label operations of real updates, it was 1.3–1.9× slower than path copying
    on local edits and gained little on long write runs).
60. **Certificates and boundary lists for strong components; zero flows solve from zero.** Four
    cells of the 0.3 index benchmark were slower than a fresh build (issue #8), each because an
    update did work that a rebuild then repeated: deleting ring arcs inside one large component
    (a bypass search around the ring), insertions closing cycles through much of a chain or
    between ten large components (ordered searches walking whole components), and flow
    insertions into a zero flow (a search before an unavoidable solve). Strong components now
    keep a certificate per multi-node component, the out-tree and in-tree that the Tarjan run
    finding it yields for free (its depth-first tree, and the arcs behind the low links with
    levels ordered by low link, then by reversed depth-first index): a removed tree arc is
    replaced by an arc from or to a node with a lower level, an `O(degree)` repair, and the
    bounded bypass search runs only when no such arc exists — by induction over the levels those
    bypasses still complete the proof, after which the component keeps no certificate. They also
    keep boundary lists (the members with arcs to or from other components, a capped superset),
    so ordered searches cross a large component through a few members. A batch whose cycles run
    through most of the graph must rewrite most union-find entries, which no incremental method
    makes cheaper than a rebuild; arcs across a quarter of the topological order are therefore
    processed first with a budget of a sixty-fourth of the graph, so such an update rebuilds
    after little work. An arc against the order out of a source component (no arc from another
    component, such as a new node) or into a sink cannot close a cycle; that end moves into the
    adjacent half of the other end's label interval without a search (every other arc out of
    the source already leads above it, every other arc into the sink comes from below), after a
    check that usually reads one entry. This also keeps the small budget from rebuilding the
    common case of a new node linked into a large reachable region.
    A zero flow has nothing to continue from: its search gets an eighth of a level search over
    the old source side, and once the sink is reachable the update solves from zero and says so
    (a rebuild with a reason) instead of reporting an incremental update. Tradeoffs: a 24-byte
    certificate slot per member of a multi-node component (about doubling the index on graphs
    with one giant component), list copies on change, and heuristics that can rebuild an update
    a full search would have finished below the normal budget (a wide arc whose searches need
    more than a sixty-fourth of the graph). Rejected: certificates for merged components (as
    costly as the merge's region; they get one at the next recomputation or rebuild),
    breadth-first trees (an extra pass per build and fewer valid replacement parents than
    depth-first levels on long cycles), a cached condensation adjacency (as large as the graph
    on acyclic inputs), one combined search per batch (still proportional to the region, most
    of the graph on `chain`), and peeling nodes off a certified component (the persistent
    union-find cannot detach a node without rewriting its component).
61. **An incremental minimum spanning forest on persistent parent links, without dynamic
    trees** (issue #9). `SpanningForest` keeps the forest of `minimum_spanning_forest`, which is
    unique because edges are ordered by weight and then by their endpoint IDs, so every update
    reproduces a fresh build exactly. Each tree is rooted, and a persistent trie stores every
    node's parent and parent-edge weight. Inserted and cheaper edges follow the cycle rule: the
    climbs from both endpoints alternate until they meet, so they cost the length of the tree
    path rather than the depth, and the heavier edge on the path leaves the forest. Removed and
    more expensive forest edges follow the cut rule: the two trees are read one adjacency entry
    at a time in turn until one runs out, and its lightest crossing edge, the reweighted edge
    itself included, reconnects them. That costs twice the smaller side's entries. Cuts run
    before insertions, so they can read the previous version's adjacency. Builds root trees at
    the middle of a longest path. One budget, `max(4096, bound + 2m)` link reads, link writes and
    entries per update, is about one fresh build in measured time: in an indicative run on the
    shared development machine, a unit of update work and an adjacency entry read by a build
    each took about 30 ns on the `standard` `chain` workload. The tree-path and cut-set climbs
    hash handles with a seeded multiply-fold hasher, because SipHash dominated their cost (the
    paired build/update ratio of `chain` insertions went from 0.86 to 1.5).
    Rejected: persistent link-cut or Euler-tour trees, the structures of the batch-dynamic
    algorithm of Tseng, Dhulipala and Shun (SPAA 2022). Their polylogarithmic bounds are
    amortized and do not survive branching, because an expensive operation can be repeated from
    the same old version, and a persistent balanced-tree design would need its own correctness
    and sharing evidence. Also rejected: per-node depths, which every re-rooting rewrites for a
    whole subtree, and per-tree sizes or labels, which every link updates across a whole tree.
    The cost is honest rather than polylogarithmic: on a path-shaped forest (the `chain`
    workload) insertions walk a third of the graph and most deletions rebuild with a reason.
62. **Incremental dominator trees: depth-based search over a persistent tree with jump
    pointers.** `dominators` keeps the dominator tree of a flow graph with a fixed root current
    along versions. Insertions run the depth-based search (DBS) of Georgiadis, Italiano, Laura
    and Santaroni (arXiv:1604.02711): the affected nodes of an arc are found in decreasing depth
    from its head and move under the nearest common ancestor of its ends; an arc into an
    unreachable part hangs the Lengauer–Tarjan tree of the newly reachable nodes under its tail
    and then inserts their arcs into the old part. Under the dynamic policy removals recompute
    the subtree of each hit node's immediate dominator with Lengauer–Tarjan (the paper's deletion
    method), growing it while nodes that became unreachable have arcs leaving it; the
    conservative policy rebuilds. The persistent state is one 12-byte entry per reachable node —
    immediate dominator, depth and a skew-binary jump pointer — in a persistent vector: dominance
    and nearest-common-ancestor queries take `O(log d)` steps, and an update copies only the
    entries of the subtrees it moves, which DBS scans anyway. Subtrees are enumerated by a
    depth-restricted search of the previous version rather than from stored child lists, which
    every move would have to rewrite. Rejected: the paper's `O(1)` dominance test (pre-order
    numbers and subtree sizes recomputed in `O(n)` after every update, a hidden full pass per
    version), pre- and postorder intervals with gap labels (a moved subtree is relabeled like a
    depth update, but exhausted gaps force relabeling beyond it), the Sreedhar–Gao–Lee DJ-graph
    (a second persistent edge structure for the same bounds) and the SNCA deletion test (valid
    only for nodes whose dominators the last static run computed). Subtrees holding more than
    half of the reachable nodes and updates whose work exceeds a quarter of the graph's adjacency
    entries rebuild with a reason, because a unit of incremental work cost about three times a
    build step in the smoke and standard benchmark checks. The costs are those of the
    algorithms, not small in general: an arc that bypasses a node high in a deep tree moves its
    whole subtree, and a removal under the root of a shallow tree rebuilds; the counters
    (`affected_nodes`, `moved_nodes`, `recomputed_nodes`, `scanned_edges`) and the benchmark's
    control-flow workload show which case occurred.
63. **Blocks for the node trie and for long adjacency lists.** Measured first
    (`Snapshot::storage_footprint` and `chronograph-bench storage`, which account for every byte
    the counting allocator sees a retained branch add, to the byte): on the standard profile, in
    33 of the 40 cohorts of the five workloads, the copied leaves of the node trie were 72–83% of
    what a retained branch of 30 or 100 edits adds (a leaf of 32 node entries of 32 bytes, 1,040
    bytes per edited node), trie branches 2–14%, rebuilt buckets 7–16% and the change set 2–4%;
    in the five `hub` cohorts whose edits touch the hubs' 1,000-entry buckets, rebuilt buckets
    took 49–80%. Two changes, each measured
    against `ec08577` with the same command: leaves of 8 node entries (272 bytes, as large as the
    branch above them; the trie gets at most one level deeper), and buckets of more than 64
    entries kept as lists of immutable blocks of 16 to 64 entries, the chunked layout of C-trees
    and PaC-trees ([research](research.md)), so that an edit copies the touched blocks and the
    block list, `O(64 + degree / 64)` entries instead of `O(degree)`, and every other block stays
    shared. A retained branch of 30 or 100 edits now costs 45–52% fewer bytes where the leaves
    dominated (directed ring, nonimproving: 79,629 → 40,721) and 54–80% fewer in the six hub
    cohorts that edit hubs (local: 255,086 → 52,158); only `chain` local, whose branches touch
    few nodes, saves less (11–17%). A base version takes 0.8% more live bytes (1.1–1.3% with
    hubs). Canonical bytes, content digests and commit IDs are unchanged, as are
    the results of traversals and of every index, fresh and advanced: a test compares them on
    histories with hubs with fingerprints computed by the code before this change (`99a03fb`;
    `ec08577` gave the same ones for the indexes it has). Readers see adjacency through a
    `Neighbors` view (iteration, positions, binary search over both layouts) instead of a slice.
    Algorithms run on the cached CSR snapshot, built once per version from the buckets; that
    build and the indexes that scan buckets directly do a little more work per node (four times
    as many leaves, a view instead of a slice), which `scripts/bench.py` and
    `scripts/bench_indexes.py` measure on a quiet machine.
    Whether a bucket is flat depends on its length only; block boundaries depend on the history
    and are never observable. Vacant trie slots hold a bucket value no node uses, because the
    block variant occupies the null value an `Option` would need (8 more bytes per slot).
    Rejected after measuring: leaves of 4 entries (about 5 more points per branch, base 1.8%
    larger). Rejected by estimate: thin node entries behind an `Arc` (the same leaf savings, but
    48 bytes per node in every base version and one more indirection per adjacency read), one
    array for both directions (a header less per node, but every directed edit copies the other
    direction too, doubling the cost at hubs), block boundaries chosen by hashing as in C-trees
    (history-independent, but blocks of geometric size make an edit copy about twice as many
    entries) and difference-encoded blocks (smaller, but no positional access or binary search).
    Deferred: a tree over the blocks, which would bound the block list an edit copies (24 bytes
    per block: about as much as the copied block at a degree of 1,000, more beyond).
    Measured on a quiet machine after merging (runs `standard-20261222` and
    `indexes-standard-20261222` against the code before, [performance](performance.md#040-index-runs)):
    a retained sibling of the shortest-path index costs 3.5–41% less, fresh builds take 2–5% longer
    and ingestion a median 3.7% longer, and incremental updates that visit many nodes pay for the
    smaller leaves: core numbers 6–53% slower (C medians), shortest-path local edits from 13% faster
    to 9% slower. Interleaved checks of the core-number index on `grid`, `chain` and `ring` against
    the leaf width: leaves of 32 entries (with the adjacency blocks) restored the update times of
    the code before, leaves of 16 entries kept 23% of the slowdown (8 entries: 28%, geometric
    means) for two thirds of the storage saving (graph storage per branch 0.65–0.71× of 32-entry
    leaves, 0.50–0.58× with 8 entries). Leaves of 8 entries stay: halving the memory of every
    retained version is the point of this layout, and the slower updates remain 17–71× faster than
    fresh builds.
64. **RDF as a directed multigraph: every term a node, every triple a parallel edge, a dataset
    one snapshot (issue #259).** `chronograph_core::rdf` reads and writes N-Triples, N-Quads,
    Turtle and TriG (RDF 1.2), and its mapping is what Datalog, OWL 2 RL, SHACL and SPARQL will
    build on ([RDF](rdf.md)). A term's node ID is the IRI itself, `_:label`, or the canonical
    N-Triples form of a literal or triple term: absolute IRIs never start with `_:`, `"` or `<<(`,
    so the kinds cannot collide, and canonical forms (lower-case language tags, `xsd:string`
    without a datatype, canonical escapes) give every term exactly one node. A triple is a
    parallel edge of weight 1 from subject to object keyed by the predicate IRI, so triple
    patterns are adjacency lookups and the key is the predicate. **Datasets** stay one snapshot:
    a triple of a named graph is keyed by `predicate`, a space and the graph's node ID (IRIs have
    no spaces), so a release of a dataset is one commit with one diff, `GRAPH` reads the keys of
    one graph and `FROM NAMED` lists them. Rejected: one snapshot per named graph (a release
    becomes several commits without a common diff, and a blank node shared by two graphs would
    need an identity across snapshots), and the graph as an edge attribute (a triple may be in
    several graphs, and attributes belong to one edge). **Annotations**: a blank reifier that
    occurs only as the subject of its own triples, reifies one asserted triple of its graph, and
    has literal values for distinct properties becomes that edge's attributes, keyed by the
    property IRI or by its local name in `https://yoichiozaki.github.io/chronograph/attr#`
    (percent-encoded). Values in canonical form become `str`, `bool`, `int` and `float`; every
    other literal becomes a value object (`{"@value", "@type"}` or `{"@value", "@language"
    [, "@direction"]}`) that keeps its exact lexical form, because a native value would change
    `0.9e0` into `9.0E-1` on the way back. Everything else stays triples, so nothing is dropped,
    and writing rejects what has no RDF form (node attributes, isolated nodes, weights other than
    1, keys that are not predicates, literal subjects, values without a literal form) instead of
    approximating it. **Blank nodes** get labels derived from the RDFC-1.0 canonical form of their
    component (the blank nodes that share triples), with a copy number for isomorphic components:
    isomorphic documents give equal content digests, and a re-import keeps the label of every
    component that did not change, so diffs between releases stay small. Rejected: the
    document's labels (arbitrary in every release), sequence numbers (every insertion shifts the
    rest), one canonicalization of the whole dataset (a change anywhere can relabel every blank
    node) and Skolem IRIs (they change the kind of the term). `load_into` replaces a workspace's
    content with a document and changes only what differs, all or nothing. **Canonicalization**
    is RDFC-1.0 on an explicit stack with a work limit (by default 1,000,000 units plus 1,000
    per blank node, counted in Hash N-Degree Quads calls, related nodes hashed, permutations and
    the identifiers they copy) that stops poison datasets with an error naming the reason. The
    issuer copy a recursion starts from is moved to it rather than copied, and a group with one
    permutation uses the frame's issuer directly; both are equivalent to the specification
    (the recursion's issuer replaces the copy; the only permutation is the chosen one), and they
    make chains of identical blank nodes quadratic instead of cubic. Blank nodes inside triple
    terms are related with their nested position (an RDF 1.2 extension; RDF 1.1 datasets get
    exactly RDFC-1.0). The **XSD value space** lives in the core (exact integers and decimals of
    any size, `float`, `double`, `date` and `dateTime` with the XPath ±14 hours rule, `None` when
    incomparable) so that SHACL and SPARQL share it. The Turtle writer uses numeric shorthand
    only for canonical lexical forms, because some readers (rdflib) normalize the lexical form of
    a numeral. In Python a `str` is always the document and an `os.PathLike` the path, without
    guessing. The W3C suites are vendored as an unmodified subset under the W3C 3-clause BSD
    License, which allows testing but no conformance claim. Costs: building a snapshot from
    1,090,000 triples takes about 4.9 s, four to six times as long as reading them, for preparing
    the content and the bulk build of the multigraph; collections of more than a few hundred
    identical values need a raised work limit; RDF/XML, JSON-LD and generalized RDF are not
    supported, and empty named graphs are not represented.
65. **Incremental Datalog: interned tuples in persistent B+ trees, counting, delete-and-rederive
    in rank order and recomputed aggregate groups (issue #260).** `datalog` materializes a
    program over the snapshot relations ([Datalog](datalog.md)) and moves with `at` like the
    other indexes. Language: rules with `:-`, `!` or `not`, comparisons, `X = expression`,
    checked 128-bit integer arithmetic (an overflow or a wrong type makes the literal false,
    never a wrapped value), a few string functions and tests, Turtle-style IRIs and `@prefix` so
    that RDFS and OWL 2 RL rules read naturally over the RDF view (`triple(S, P, O)` is
    `pedge(S, O, P)`), and Soufflé's aggregate syntax `V = count : { body }`, `V = sum E : {
    body }` (group variables are those shared with the rest of the rule, so no grouping clause is
    needed). Equality is exact and typed (`1 != 1.0`, as for attributes); orderings compare
    numbers by value. Program errors reuse `QuerySyntax` with a position (a character index in
    Python, as for queries); `max_facts` and `max_work` raise the new `Error::LimitExceeded`
    (Python `LimitExceededError`). Storage: values are interned (a persistent dictionary) and a
    relation is a persistent B+ tree of fixed-width ID tuples with one `u64` per fact (a
    derivation count or a rank), plus one secondary tree per column order the join plans read; an
    update copies the paths it writes, versions share the rest and siblings never interfere.
    Rejected: hash maps per version (a full copy per version, hash-order iteration) and hash
    tries (no ordered prefix scans for joins). Evaluation is semi-naive with greedy join plans
    (bound columns first, filters as soon as their variables are bound, snapshot relations on
    ties); a fact's rank is the round that first derived it. Maintenance per stratum: counting
    for non-recursive relations (Gupta, Mumick and Subrahmanian), with each changed literal read
    against the new version before it and the old one after it so simultaneous changes count each
    derivation once; delete and rederive for recursive relations, where deletion follows ranks:
    facts that lost a derivation are checked in increasing rank order and kept when a derivation
    from lower ranks remains, so overdeletion stops at facts with another well-founded
    derivation while cyclic support cannot keep facts alive. This replaced plain DRed overdeletion
    after the quick benchmark ([performance](performance.md#incremental-datalog-05)): on the
    transitive closure of a 400-node DAG (60,406 facts), deleting one arc overdeleted 16,010 facts
    on average before exhausting the budget, and the update rebuilt at 0.7 times the speed of a
    fresh evaluation; with ranks it deleted 21 facts and ran 147 times faster. Rejected: counting
    through recursion (counts on cycles never reach zero; exact per-round counts as in DBSP or
    differential dataflow store a count per fact and round), and the backward search of Motik et
    al.'s FBF, which can explore large proofs to save a deletion that rederivation recovers
    anyway. Aggregates keep their groups in a hidden relation and recompute, from their body in
    the new version, the groups whose matches changed (found through the changed literals, in the
    old version for lost matches) rather than maintaining per-group multisets for `min` and `max`.
    Negated atoms and aggregates of lower strata change for the keys whose truth or value differs
    between the versions. Policies follow the other indexes: conservative maintains insertions
    into programs without negation or aggregates and rebuilds, with the first deleting change as
    the reason, otherwise (a changed attribute or label counts as a deletion); dynamic maintains
    everything. The budget is half the work of the last full evaluation in the index's history
    (at least 4,096 units, at most `max_work`), because a unit of incremental deletion work cost
    about twice a unit of evaluation in the benchmark: with the full work as the budget, the two
    adverse deletion batches of the quick benchmark took 3.8 and 7.2 times as long as a fresh
    evaluation of their target, with half of it 2.1 and 3.9 times. (Decision 100 replaced this
    budget by an estimate.) Explanations take the first
    rule in program order with an instance whose premises in the stratum have lower ranks
    (smallest bindings first), which makes them well-founded; they may differ from those of a
    fresh evaluation.
66. **Cypher updates with the revised semantics, on one pipeline over a graph view** (issue
    #261). `execute` runs statements with `CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE` and
    `FOREACH` on a `Graph` workspace, and both `query` and `execute` read with `WITH`, `UNWIND`,
    `OPTIONAL MATCH`, `UNION`, `CASE`, list comprehensions, quantifiers and pattern predicates
    ([query language](query.md#changing-a-workspace)). The semantics are the revised ones of
    Green, Guagliardo, Libkin, Lindaaker, Marsault, Plantikow, Schuster, Selmer and Voigt
    (*Updating Graph Databases with Cypher*, PVLDB 12(12), 2019), the changes Neo4j decided on
    after that study: clauses apply one after the other to all rows, and reads after writes need
    no `WITH`; `SET` is atomic (every item is evaluated for every row on the input graph, then
    all changes apply, so `SET a.x = b.x, b.x = a.x` swaps) and two different values for one
    property are an error; `DELETE` is atomic, deleting a node that keeps a relationship without
    `DETACH` is an error, and references to deleted elements become `null`. `MERGE` is the
    variant the issue calls atomic per row: rows are processed in their deterministic order, each
    matches against the graph as the earlier rows left it and creates its whole pattern where
    nothing matches, and its `ON MATCH SET` / `ON CREATE SET` are atomic. It is the openCypher 9
    semantics that the TCK tests (62 of its 75 `MERGE` scenarios pass; the other 13 need named
    paths, `split()`, two relationships between one pair, or `keys()` without labels and types),
    and it is deterministic here because the row order is. Rejected: the paper's atomic `MERGE` (`MERGE ALL`, matching every
    row against the input graph only), which creates a node per duplicate row where users and the
    TCK expect one, and its collapse variants (`MERGE SAME`), whose minimization is not part of
    openCypher 9; both could be added later as explicit clauses. The property-graph model maps
    as for reading: labels are the `label` / `labels` attributes (added labels go to `labels`),
    a relationship's type is its `type` attribute, and the `weight` property of a relationship
    is its `u64` weight (default 1, never an attribute, not removable); a created node's ID is
    the next decimal number from the workspace's node count that no node uses, so IDs are
    deterministic and never reused within a statement. A simple graph refuses a second edge
    (`EdgeExists`); a multigraph gets a parallel edge with the key `add_parallel_edge` picks,
    and relationship updates that would have to choose among parallel edges (`SET`, `REMOVE`,
    `MERGE` of relationships) raise `RequiresSimpleGraph`. Atomicity: a statement runs on a
    working copy that shares the workspace's persistent state (no copy) and keeps only its
    created, deleted and changed elements beside a dense view of that state; the net changes
    are applied in one `Graph::transaction` after the whole statement succeeded, so an error
    leaves the workspace, its pending changes and its interned IDs untouched. Rejected: applying
    each clause to the workspace and undoing on error (undo logs for every edit kind, and IDs
    interned by a failed statement would leak), and cloning the workspace (a full copy per
    statement). The engine became a planner and a pipeline of operators over a `GraphView`
    trait, implemented by a snapshot's dense adjacency and by the working copy, with the pattern
    matcher separate from projection and aggregation and able to start from bound nodes, which
    #266 (standing queries) builds on. Read semantics did not change (the existing tests pass
    unchanged). Conformance: the vendored openCypher TCK subset passes 540 of 637 scenarios (535
    since the runner checks which error a scenario expects, decision 83); the
    97 others are listed with their reasons (temporal values, named paths, `rand()`, parallel
    relationships in a simple graph, labels as attributes, two grouping rules, `split()`). An
    independent reference interpreter on map models checks random statements, failures
    included. Measured against the engine before ([performance](performance.md#query-engine-05)):
    every measured query that reads the graph took 0.50–1.04 times as long (a first version was
    up to 15% slower until the evaluator's hot path was kept small), and the fixed cost per query
    grew by about 0.5 µs.
    Costs: a statement that reads the graph builds the workspace's dense adjacency (one pass),
    and without indexes `MERGE` scans the graph for every row (decision 98 added them). Extensions beyond openCypher, all
    documented: `WHERE` after a `WITH` that neither aggregates nor uses `DISTINCT` may read the
    variables before the projection, like `ORDER BY`; the grouping rules of `RETURN` apply to
    `WITH`.
67. **Exact linear programming with checked certificates; multicommodity flows by exact column
    generation (issue #262).** `chronograph_core::lp` solves linear programs with rational data
    exactly, and every answer carries a certificate that the solver checks in rational
    arithmetic before it returns it: values, duals and reduced costs (primal and dual
    feasibility, complementary slackness, equal objectives), Farkas multipliers, or a feasible
    point and an improving ray. A failed check is a bug, reported as an error, never returned as
    an answer. The method is the one of Applegate, Cook, Dash and Espinoza (QSopt_ex). A
    floating-point bounded primal simplex finds a candidate basis, which is factored and solved
    again in rational arithmetic, and the exact simplex continues from it only if it is not
    optimal. One simplex, generic over the number type, serves both: every row gets a logical
    variable that carries its relation as bounds, phase 1 is Wolfe's composite method (so it
    starts from any basis, including the floating-point one), and pricing is Dantzig's with
    smallest-index ties, switching to Bland's rule after 25 consecutive degenerate pivots until
    the objective moves (Beale's example cycles without the switch; a mutation control removes
    it). The basis is a sparse LU (singletons, then Markowitz with a threshold for floats) with
    eta updates; a singular basis trades its dependent columns for logicals.
    - **Numbers.** `chronograph-core` must stay std-only, so it gets its own `BigInt` (inline
      `i64`, 32-bit limbs, Knuth's algorithm D, Euclid's gcd finished by Stein's) and
      `Rational` (lowest terms, fast paths for 64- and 128-bit values). Floats convert at their
      exact binary value in Python and WebAssembly alike, and Python integers cross the
      boundary as bytes, so no size or digit limit applies.
    - **Multicommodity flows** (maximum total, maximum concurrent and minimum cost) use the path
      formulation by column generation (Ford and Fulkerson, 1958). Rows exist only for the edges
      that generated paths use, and pricing is one Dijkstra search per distinct source under the
      dual edge prices. Rounds use floating-point duals while they find paths; the last rounds
      solve and price exactly (integer distances when a common denominator fits 64 bits,
      rationals otherwise), and generation stops only when no path has a negative reduced cost
      in exact arithmetic. The final duals are the certificate, edge lengths and one potential
      per commodity, and the check repeats its own shortest-path searches. Minimum cost first
      minimizes artificial flow (phase 1), whose duals certify infeasibility. One commodity
      gives exactly `maximum_flow_value`.
    - **Bindings.** Python returns `Fraction`s (`linear_program`, `multicommodity_flow`) with
      SciPy's defaults for bounds; WebAssembly returns `"p/q"` strings, always with the
      denominator.
    - **Rejected.** An exact simplex alone: 6–120× slower on the measured programs
      ([performance](performance.md#exact-linear-programs-and-multicommodity-flows-05)).
      Floating-point answers with a tolerance check, which cannot prove infeasibility or
      optimality. External solvers (HiGHS, SoPlex, QSopt_ex): dependencies, and no exact
      certificates from the floating-point ones. The arc formulation for multicommodity flows:
      one variable per commodity and arc, 3,846 × 6,866 for the Resilience Lab, where column
      generation keeps about 12,800 paths. (1 + ε)-approximation schemes (Garg–Könemann,
      Fleischer): not exact, although their lengths are the same kind of certificate.
    - **Costs.** The floating-point simplex is a plain one: Dantzig pricing, an eta file, no
      presolve. It is 2–108× slower than HiGHS on the larger measured programs, and maximum
      concurrent flows with many long paths take minutes (200 s for 100 commodities on a
      30 × 30 grid). Devex pricing, hypersparse solves and Forrest–Tomlin updates are the known
      remedies, left for later.
    - **Resilience Lab (#257).** The product families are commodities that share the lanes. A
      family's demand share equals its plants' share of production, and production outside the
      plant table holds every family proportionally, so merging the families gives the
      single-commodity network exactly. The families can therefore never deliver more, which
      the lab asserts for every event. They are solved for the intact network and the reference
      events (84 flows, 53 s), not for the planning samples: at about 0.6 s per flow against
      about a millisecond per incremental single-commodity update, the planner stays
      single-commodity.
68. **Ontologies: the rule sets as Datalog programs, class-level reasoning with fresh instances,
    and exact repair by implicit hitting sets (issue #263).** `chronograph.ontology` reasons,
    aligns, repairs and integrates over RDF snapshots ([ontologies](ontology.md)).
    - **Reasoning.** RDFS entailment and the OWL 2 RL/RDF rules (tables 4–7 and 9) are built-in
      Datalog programs over the `triple` relation of #260, one clause or more per rule, with a
      table from clauses to rule names. A relation `t(S, P, O)` holds every asserted and
      entailed triple, generalized ones included; the default graph alone is asserted (keys
      with a space are named graphs). `LIST[...]` is a handful of helper relations over
      well-formed lists. Rules that conclude `false` derive `inconsistent(rule, terms...)`
      facts, so the closure stays the closure of the other rules and every violation is
      listed. A `Reasoner` is therefore a Datalog index: `at` is `Datalog::at` (counting,
      delete-and-rederive, budgets, rebuild reasons, shared persistent state), it equals a fresh
      reasoner by construction, and `explain` is Datalog's derivation with the specification's
      rule names. The datatype rules (table 8) are excluded, as the issue allowed: they need
      every OWL 2 value space inside the rules and add a triple per literal, so cardinalities are
      matched by their canonical literals (they are covered since decision 99). Rejected: a dedicated forward-chaining engine (a
      second maintenance algorithm to verify), and writing entailments into the snapshot
      (versions would mix asserted and inferred triples; `materialize` makes that an explicit,
      marked commit).
    - **Classes.** OWL 2 RL/RDF types individuals; it has no test for the subsumption or
      satisfiability of classes without instances. The class-level rules apply the instance
      rules that type an individual to one fresh instance of every named class (`ptype`,
      `pval`, `pall`) and derive `unsat` when it violates a rule that concludes `false`, in the
      same program, so they are incremental and explained like everything else. They are sound
      and do not follow the fresh instances' interactions with other individuals. On 60
      generated ontologies they give exactly the types owlrl derives for real fresh individuals
      (15 more with `owl:hasValue` check soundness only). Rejected: adding fresh individuals to
      the snapshot (they would show up in the triples and inconsistencies, one copy per class
      and version), and a tableau reasoner for OWL 2 DL (out of scope; the issue asks for RL).
    - **Oracle.** owlrl 7.6.2 on rdflib, pinned for every CI interpreter, compares entailments
      and inconsistencies on 150 + 150 generated ontologies. Where owlrl departs from the
      specification (`rdf:type rdfs:Resource` from its first round only, the last list member
      skipped in `prp-key`, `eq-diff2`, `eq-diff3` and `prp-adp`) or implements the excluded
      datatype rules, the tests leave those triples out and check the specification's rule
      directly.
    - **Alignment.** Lexical matchers (normalized labels and synonyms, equal names 1 or 0.9, a
      soft token similarity with ISUB between tokens) and structural ones
      (similarity flooding and LogMap-style neighbourhood agreement around mutually best
      anchors), combined as the larger of the equal-name score and `0.6 × lexical + 0.4 ×
      structure`, then a greedy one-to-one selection whose ties go to the smaller source and
      target IRIs. Every step uses sorted maps and platform-independent arithmetic, so results
      do not depend on hash order or threads. The weights were tuned on seeds 0–4 of the
      generator and are reported on seeds 100–119: F1 1.000, 0.956, 0.887 and 0.831 at label
      noise 0, 0.2, 0.4 and 0.6, against 0.980, 0.930, 0.858 and 0.789 for the lexical
      matchers alone. Rejected: learned matchers and external background knowledge
      (dependencies, nondeterminism), and many-to-many alignments (repair and integration expect
      one equivalent per class, as most evaluations do).
    - **Repair.** A conflict is the set of correspondences among the asserted premises of an
      `unsat` derivation, minimized by dropping one at a time while the class stays
      unsatisfiable. The greedy repair (ALCOMO, LogMap) keeps a maximal coherent subset in
      order of decreasing confidence. The exact one computes implicit hitting sets: a
      minimum-weight hitting set of the conflicts found so far (branch and bound with a lower
      bound from disjoint conflicts, weights in exact millionths, ties by count and then the
      sorted indexes), then reasons again and adds the conflicts that remain, until none does.
      The result is optimal because every repair hits every conflict found, so it weighs at
      least as much as the minimum hitting set, which is itself a repair at the end. `auto`
      falls back to greedy past `exact_limit` (40) correspondences in conflicts or `max_nodes`
      (10⁶) search nodes, with the reason. Rejected: computing all justifications upfront
      (exponentially many), MaxSAT solvers (dependencies), and floating-point weights (sums
      that tie on one platform and not another).
    - **Integration.** A commit on a branch of `a` with the triples of `b` and of the kept
      correspondences; IRIs and namespaces stay as they are, and each correspondence's
      `confidence`, `matcher` and `provenance` are edge attributes, which the RDF mapping of #259
      writes as RDF 1.2 annotations. The taxonomy view groups equivalent classes and keeps the
      transitive reduction of the entailed subsumptions between groups. Rejected: renaming the
      classes of `b` into `a`'s namespace (loses where they came from and breaks references),
      and `owl:sameAs` between classes (individual equality in RL, not class equivalence).
    - **Costs** ([performance](performance.md#ontology-reasoning-alignment-and-repair-05)). On
      a generated ontology of 24,798 asserted triples, a fresh OWL 2 RL reasoner took 2.2 s
      (273,192 triples), one inserted or deleted triple 0.24 ms or 2.0 ms; 100 deletions
      exhausted their budget and rebuilt. OWL 2 RL entails `owl:sameAs` for every term
      (`eq-ref`), and the class-level rules add a fact per class and superclass. Aligning two
      1,000-class ontologies took 82 ms; repairing 60-class alignments took a median of 35 ms
      (greedy) and 43 ms (exact). The WebAssembly protocol exposes the same operations
      (`reasoner` indexes and `ontology_*`) for the Ontology Studio demo (#267).
69. **SHACL Core kept current by a backward dependency search over the target version, with a
    linear-time regular-expression engine of its own (issue #264).** `chronograph_core::shacl`
    implements SHACL Core in full ([SHACL](shacl.md)): every target kind (class targets through
    `rdfs:subClassOf*` in the data graph, implicit class targets), node and property shapes with
    every path form, all Core components, severities, messages and `sh:deactivated`. The data
    graph is one graph of the snapshot (the default graph or a named graph); annotations folded
    into edge attributes are not part of it. Results are a multiset, as in pyshacl, sorted by
    focus node, shape, component, path, value, severity and messages; the report graph is
    returned as a snapshot.
    - **Choices where SHACL leaves room.** Recursive shapes are rejected, with the cycle in the
      error, rather than adopting one of the proposed semantics for them, and SHACL-SPARQL is
      ignored (decision 99 changed both). Range and pair comparisons use the SPARQL operator mapping of the shared
      `rdf::xsd` value space, and an incomparable pair fails (pyshacl compares IRIs as text).
      `sh:datatype` checks lexical forms for the XSD datatypes `rdf::xsd` knows and accepts other
      datatypes by IRI. Boolean parameters are on only for the lexical form `true` (W3C test
      `uniqueLang-002`), and a node with `rdf:first` is read as a sequence path even if it has
      other path predicates (`path-strange-*`).
    - **Updates.** The shapes compile into one access automaton: states for the entry and the
      values of every shape, the steps of every path's NFA as transitions, ε-links from a value
      state to the shapes that check the value, and per state what a validation reads there
      (`rdf:type`, all outgoing triples for `sh:closed`, or the outgoing triples of a
      predicate). `at` takes the net triple changes of the commits on the way, seeds the
      automaton's states that read or step through each changed triple, and searches backwards
      over the target version to the (shape, focus node) pairs that reach a seed; the focus
      nodes that gain or lose a target are added, and the candidates are validated again. One
      search suffices: if the old validation of a pair read a changed triple, the first changed
      triple on its walk there is itself a seed, and the walk up to it crosses only unchanged
      triples, present in the target. An `rdfs:subClassOf` change that alters the subclasses of
      a class the shapes use can change the instances of that class without bound, so it
      rebuilds with the reason; the budget is half the work of the last full validation (at
      least 4,096 units; since decision 100 for the search only); the conservative policy
      rebuilds when a commit removes a triple whose predicate the shapes read (any triple if a
      shape is closed), naming it.
      Rejected: revalidating every focus node of a shape that reads a changed predicate (one
      changed email would revalidate every person), recording what each validation read (memory
      for everything read, rewritten by every update), and a second search over the previous
      version (the argument above makes it redundant).
    - **Storage.** Non-empty result lists live in Datalog's persistent B+ tree (`datalog::tree`,
      now shared within the crate), keyed by the root shape and a 64-bit FNV-1a hash of the focus
      node with buckets for collisions: an update copies the paths it writes
      (`copied_blocks`), versions share the rest and siblings never interfere.
    - **Regular expressions.** `sh:pattern` needs the regular expressions of XML Schema with the
      XPath extensions (`fn:matches`, `fn:replace`), which SPARQL's `REGEX` shares, so
      `chronograph_core::regex` implements them std-only: flags `s`, `m`, `i`, `x`, `q`,
      character class subtraction, `\i` and `\c`, and Unicode general categories and blocks from
      tables generated from the Unicode Character Database 18.0, the version of the pinned
      toolchain's case mappings that the `i` flag uses (the Unicode License v3 notice is in
      THIRD-PARTY-NOTICES.txt and in the WebAssembly engine's notices). Patterns compile to a
      Thompson NFA run by a Pike VM: linear in the text, so a shapes graph from anywhere cannot
      make validation hang; back-references, which XML Schema lacks, are rejected. Rejected: the
      `regex` crate (a dependency for a std-only core, and another syntax: no subtraction, no
      `\i`, a different `$`) and backtracking (exponential patterns). Known deviation, documented:
      an iteration of an unbounded loop never restarts where it started, so for loops whose body
      can match the empty string the extent and groups of a match can differ from Perl-style
      engines, never whether or where a match starts.
    - **Evidence.** The 98 SHACL Core tests of the W3C suite pass, none excluded, and each is
      also replayed incrementally; pyshacl agrees on 2,553 results of 60 random graphs; 24
      random branching histories of 30 versions match a fresh validation under both policies;
      nine mutation controls. On 131,364 triples, a one-triple change costs 0.03–0.05 ms
      against 176 ms for a fresh validation, a change 5,000 focus nodes depend on 50 ms, and a
      class-hierarchy change rebuilds at the cost of a fresh validation
      ([performance](performance.md#shacl-validation-05)).
70. **SPARQL 1.1 read directly from the RDF mapping, with an order of solutions that depends only
    on the content (issue #265).** `chronograph_core::sparql` ([SPARQL](sparql.md)) parses
    queries and update requests with a hand-written recursive-descent parser, translates them
    into the algebra of section 18 (variables become row slots; scopes, grouping and blank node
    labels are checked before evaluation) and evaluates bottom up over multisets of rows of
    term IDs. A query on a snapshot sees exactly that version; an update is one transaction of a
    workspace.
    - **No separate store.** A triple pattern with a bound subject reads that node's outgoing
      adjacency and the predicate keys of each edge's records, one with a bound object its
      incoming adjacency, one with both bound a single record. A pattern with only its predicate
      bound reads an index of edge keys (`(subject, object)` lists in node ID order, the named
      graphs, the annotations), built in one pass over the edges by the first query that needs
      it and kept with the snapshot, so the next queries on that version pay nothing. A term ID
      is the node handle for a term of the snapshot and an index into a per-query table
      otherwise, so every term has one ID. Named graphs are the graph part of edge keys, and
      folded annotations are queried as the reifier triples `rdf::serialize` writes, with the
      same blank node labels. Rejected: copying every version into a quad store (time and
      memory proportional to the dataset for each version), and persistent SPOG permutations in
      every snapshot (every edit would pay for them, used or not).
    - **Evaluation.** Joins with a basic graph pattern on the right are evaluated per left row
      with the row's bindings; other joins hash on the variables both sides always bind. Triple
      patterns are ordered by what they can match: both ends bound, then one end bound by the
      number of neighbors of that end (a variable bound by an earlier pattern counts as one),
      then the predicate alone by its number of triples, then paths. Closures are breadth-first
      searches with set semantics and stop at a bound end. `EXISTS` substitutes the current
      solution into its pattern.
    - **Determinism.** Without `ORDER BY` the order of solutions depends only on the query, its
      options and the content: adjacency and index lists are in node ID order, groups keep the
      order of their first solution, sorts are stable and the planner's estimates are computed
      from the content, so two snapshots with the same digest give the same rows in the same
      order whatever their histories. `NOW()` is an option (Chronograph never reads a clock),
      `RAND()`, `UUID()` and `STRUUID()` are sequences of a seed, `BNODE()` labels counters.
    - **Values.** Integers and decimals are exact; a decimal division that does not terminate is
      rounded half to even to 28 significant digits (Python's `decimal` context, so rdflib
      agrees). Literals of the supported datatypes compare by value and literals of different
      value spaces are different; two different literals of an unsupported datatype are an
      error. `ORDER BY` is a total order across the kinds of terms.
    - **Regular expressions.** `REGEX` and `REPLACE` are `fn:matches` and `fn:replace` on
      `chronograph_core::regex` (issue #264), the engine SHACL uses too: XML Schema patterns with
      the XPath extensions, linear-time matching, the flags `s`, `m`, `i`, `x` and `q`, and a
      pattern usually compiled once per evaluation. An invalid pattern or flag, a `REPLACE` pattern that
      matches the empty string and an invalid replacement are expression errors, as in XPath.
      Differences from the XPath 2.0 functions that SPARQL 1.1 cites: no back-references (an
      error; they would make matching exponential), and `q` and non-capturing groups (XPath 3.1,
      cited by SPARQL 1.2) are accepted.
    - **Updates.** A request is one transaction: all or nothing, every operation sees the ones
      before it, and `DELETE` / `INSERT ... WHERE` evaluates its pattern first, then deletes,
      then inserts. Changes of ground triples without annotations edit the parallel edges they
      touch; a change that involves blank nodes or annotations re-derives the mapping of the
      whole resulting dataset, exactly as `rdf::load_into` would, so blank node labels stay
      stable and annotations fold (only of the part it concerns since decision 79). The mapping has
      no empty graphs: `CREATE` changes nothing,
      and `CLEAR`, `DROP`, `ADD`, `MOVE` and `COPY` of a graph without triples fail unless
      `SILENT`. `LOAD` is refused unless `SILENT`: Chronograph does not fetch documents.
    - **Verification.** The W3C SPARQL 1.1 query and update tests are vendored under the W3C
      3-clause BSD License (all 524 pass). rdflib's
      SPARQL engine is the oracle of generated queries and updates; it departs from the
      specification in more than a dozen places, which the generators avoid and a test pins.
    - **Rejected.** An existing engine (Oxigraph's `spareval`, Jena): dependencies of the
      std-only core and their own storage. A streaming engine that stops at `LIMIT`: bottom-up
      multisets keep the algebra's semantics literal and the order deterministic (decision 95
      has one that keeps both).
    - **Costs.** Every intermediate multiset is materialized (`max_solutions` bounds it), so
      `LIMIT` and `ASK` do not stop early except in closures between bound ends (no longer since
      decision 95). The index of
      edge keys costs a pass over the edges on the first query that reads a predicate alone
      (0.18 s for 1,060,000 edges). An update with blank nodes or annotations costs about as much
      as loading the whole dataset (5.6 s for 1,090,000 triples; no longer since decision 79).
      `SERVICE` and entailment regimes are not supported. The XML, CSV and TSV results formats and the
      SPARQL 1.2 syntax (decision 95) came later.
71. **Standing queries: delta queries from every changed element, results in persistent B+ trees
    ordered by match keys, recomputation wherever maintenance would not be exact (issue #266).**
    `standing_query` evaluates a read query once and moves with `at` like the other indexes
    ([standing queries](standing-queries.md)). Its result always equals `query` on the version:
    the same rows in the same order, and the same errors. `changes` and `timeline` return change
    feeds. It is a dedicated type, like the built-in indexes, rather than an
    `IncrementalAlgorithm`, because it carries more than a state beside the version: the
    compiled statement, its policy, the budget of its history, per-update stats and the feed
    recorded by the update.
    - **Delta queries.** A match whose elements did not change, as far as the query reads them
      (the attributes it reads; weights and degrees only if it reads them), exists in both
      versions or in neither, with the same values. The others are found with delta queries in
      the style of Graphflow's Delta Generic Join (Kankanamge, Sahu, Mhedhbi, Chen and
      Salihoglu, SIGMOD 2017): one per step of the patterns and changed element that the step can
      bind (a node at a pattern's start, an edge in each orientation the step allows, a node
      reached through an unchanged edge), binding the steps before it to unchanged elements only
      and the steps after it freely. A match is therefore found once, from the first step that
      binds a changed element, even when a batch changes several of its elements. Run on the
      previous version, the delta queries find the lost matches; on the target, the gained ones.
      Unlike Delta Generic Join, which joins every delta query in an order of its own, the search
      first finds the unchanged prefixes before the seed and then runs the query's own
      depth-first search forced through the prefix and the seed. Every check (labels,
      properties, `WHERE` conjuncts) is then evaluated on exactly the changed partial matches
      that `query` evaluates it on, so an update meets an error (an overflow, a type error)
      exactly when `query` does, and then returns `query`'s own error.
    - **Graph access.** The matcher reads the version's persistent state through lineage-stable
      node handles. Rejected: the dense adjacency that `query` builds for a snapshot, which costs
      `O(n + m)` per version (about 2.5 ms on the 20,000-node benchmark graph, where a one-edit
      update takes 0.05–0.14 ms).
    - **Keys and order.** A match's key is the node each step chose, compared by ID, plus whether
      an undirected step took an incoming arc of a directed graph. Ordering by key reproduces the
      order in which `query` enumerates matches. The result is a persistent B+ tree of rows keyed
      by their `ORDER BY` values and the key of their first match, so ties come out in
      enumeration order as from a stable sort. The tree takes its comparator per operation,
      because IDs order handles through the names of each version. `SKIP` and `LIMIT` are applied
      by position when the result is read. An update copies the tree nodes it writes; versions
      and siblings share the rest. Rejected: sorted vectors (a full copy per update) and hash
      maps (no order).
    - **Aggregation and `DISTINCT`.** A persistent tree of groups, each with its members by key.
      `count(*)`, `count(x)` and `sum` of integers are maintained through counts. The other
      aggregates are computed again from the members of the groups whose matches changed, in
      key order. That includes `sum` of floats, because its rounding depends on the order of the
      additions. A group's row is evaluated on its first member with the aggregate calls
      replaced by their values, so an aggregate is evaluated only where `query` evaluates it
      (in a `CASE`, only in the branch taken). An update applies all removals before all
      insertions: the property tests found that otherwise, when a match moved between groups,
      the row of the group it joined could collide with the row of the group it left, both keyed
      by that match. Rejected: counts without members, which can neither recompute `min`, `max`
      or `collect` nor find a group's first member.
    - **Change feeds** are the multiset difference of the two results (of the pages, for paged
      queries). Their rows are in a fixed order of values, because the result's order does not
      say which of two equal rows changed; the property tests found feeds in result order
      ill-defined for duplicate rows. The update records the feed between a version and the one
      `at` derived from it; between other versions it is computed from both results.
    - **Recomputation.** `OPTIONAL MATCH`, `UNWIND`, `WITH`, `UNION`, variable-length
      relationships, pattern predicates, `EXISTS` subqueries and a relationship variable used
      twice make a query that is evaluated from scratch on every version, with the construct as
      the reason. So is a query whose full evaluation raises an error that `query` does not,
      because the error lies beyond the `SKIP` and `LIMIT` page where `query` stops. Rejected:
      incremental support for these constructs in this issue; each needs its own delta rules,
      and a wrong rule would break the equality with `query`.
    - **Policies and budget.** Conservative, the default, maintains insertions and rebuilds, with
      the first such change as the reason, on a removed node or edge, a changed weight the query
      reads, or a changed attribute it reads of an element that existed before; dynamic
      maintains everything. The budget is the work of the last full evaluation in the history
      (at least 4,096 units): an update that would do more work than evaluating from scratch
      rebuilds.
    - **Costs** ([performance](performance.md#standing-queries-05)). One edit was 163–4,038
      times faster than a fresh query on the benchmark graph, 100 edits 13–231 times. Building
      costs 1.2–1.7 times a fresh query, because every match is kept with its key: for
      aggregation and `DISTINCT` every match of every group, and for paged queries every match,
      not only the page. Patterns that a seed does not reach (`MATCH (a)-->(b), (c)`) and steps
      before a seed that join on nothing are enumerated as `query` enumerates them.
72. **Ontology Studio: one curated lineage that three incremental indexes follow, seeded
    synthetic data committed with a freshness check, and the application logic apart from the
    page (issue #267).** The second showcase application integrates two ontologies in the browser
    on the WebAssembly build ([Ontology Studio](ontology-studio.md)), with the JSON protocol as
    its only interface to the engine and no other dependency.
    - **One lineage.** The clinic's ontology is the root; the case reports, the integration of
      the registry (`ontology_integrate` with `repair: false`, so that the reasoner shows what
      the alignment breaks), every accepted or rejected correspondence, the repair, the
      curators' commits, merges, conflict resolutions, SPARQL updates and undos are its commits.
      Instance data shares the default graph with the ontologies, because the SHACL validator
      reads one graph and its diagnosis check walks the alignment's equivalences. Rejected:
      the cases in a named graph (the validator would not see the hierarchy), and a separate
      lineage for the closure (`ontology_materialize` makes a child of each version, so a
      validator could not follow the closures with `index_at`).
    - **Three indexes built once.** An OWL 2 RL reasoner, a SHACL validator and a standing Cypher
      query that lists the correspondences with their annotations are built on the root, and
      every new version moves all three from its parent with `index_at`; the standing query's
      change feed is each commit's alignment diff. The case reports exceed the validator's work
      budget and the integration of the whole registry exceeds the budgets of all three, so they
      rebuild there, with the reason shown; every later commit of the bundled scenario updated
      all three incrementally. (Since decision 100 the validator follows the case reports, and the
      reasoner the integration.) Rejected: fresh indexes per version (the point of the demo is
      that they are not needed) and computing the alignment in JavaScript from the triples (the
      standing query keeps it exact and incremental).
    - **Repair on the current version.** `ontology_repair` takes two ontologies, so the studio
      passes the version without its correspondences (a scratch commit, released at once), an
      empty ontology and the correspondences the standing query lists. The repair then sees the
      curators' fixes; classes the ontologies alone make unsatisfiable are `preexisting`.
      Rejected: repairing against the original sources, which would keep suggesting the removal
      of a correspondence after a curator fixed the ontology that broke it.
    - **Merges and undo.** Conflicts of the three-way merge are resolved by one commit on the
      side that gives way, which sets each conflicting triple to the other side's value, and
      the merge runs again; both branches stay as they were until then. Undo is `revert` for a
      commit in the branch's history and, for a commit that came in through a merge (a merge
      copies changes, not commits), its inverse change applied with `apply_diff`. Rejected:
      editing the change set of a merge (the pair-level edge changes of a multigraph diff must
      stay consistent with its records), and a merge commit with two parents, which the
      engine does not have.
    - **Data.** `scripts/ontology_studio_data.py` writes two disease and anatomy ontologies from
      one inventory written for the demo, the reference alignment, three deliberate modelling
      errors (two misclassifications in the registry and a homonym), 160 case reports with
      injected errors, SHACL shapes and the curators' scenario. Standard library only, with its
      own SplitMix64, so a seed gives the same bytes everywhere; the bundle is committed under
      `site/demo/ontology/data`, `--check` and the site build refuse a stale copy, and the
      tests check that seeds 1–3 keep the same story. Rejected: `ontology_generate` (pseudo-word
      labels tell no story and have no instance data or shapes), third-party ontologies (unclear
      licenses), and generating the data at build time (the Node checks in the CI job `wasm`
      would need Python and the page could not be served from the source tree).
    - **Logic apart from the page.** `studio.js` has no DOM access, so
      `tests/wasm/ontology_studio.mjs` runs the whole workflow under Node.js against the real
      module, inside `smoke.mjs` and so in the CI job `wasm`; `app.js` only renders. The Query
      view's languages are entries of `QUERY_BACKENDS`, and SPARQL is enabled when the engine
      answers `sparql_query`. A headless check (`tests/site/ontology_studio_browser.mjs`) drives
      a local Chromium-family browser through the DevTools protocol with Node's WebSocket
      client, without a dependency, and is run by hand because the profiles do not build the
      `wasm32` module.
    - **Every number from the engine.** Counts, scores, modes, counters and times shown on the
      page come from engine responses (or from timing engine calls); the page contains no
      result. The engine runs on the page's thread: the pipeline takes about half a second of
      engine time, and a Web Worker would complicate the synchronous logic that the Node checks
      run. Costs ([performance](performance.md#ontology-studio-05)): the page is ready about a
      second after navigation; a curation commit updates the reasoner in 18 ms against 144 ms
      for a fresh build, the validator in 0.06 ms against 4.9 ms; moving the reasoner onto the
      integration costs 22% more than a fresh build because it rebuilds after its budget.
    - The undo rule changed in 73: undo is plain `revert` for every commit offered.
73. **A merge commit records the version it merged, and `revert` follows the records (issue
    #268).** `revert(snapshot, version_id)` accepted only `snapshot` and its ancestors, so a commit
    that reached a branch through a three-way merge raised `LineageError` although its changes
    were part of the merged content, and the Ontology Studio undid such commits with
    `apply_diff(diff(commit, parent))`. A merge commit did not record `theirs`, and nothing else
    leads from a snapshot to the metadata of a commit off its first-parent chain, so the commit
    could not even be found from its version ID.
    - **The record.** A merge commit keeps its single parent `ours` and also links to `theirs`,
      in memory like the parent link. Ancestry, histories, time travel, diffs, later merges (changed
      by 101) and commit IDs (changed by 97) ignore the link, so the lineage stays a tree and no
      other result changes.
      `rebase` and `amend` replay a merge commit with the same record.
    - **The rule.** `snapshot` contains a commit when the commit is reached from it through
      parents and merge records: an ancestor, or recursively a version in the history of a
      version merged into `snapshot` or one of its ancestors. `revert` accepts exactly those
      commits and applies the inverse of the commit's own changes, `diff(commit, parent)`, with
      the three-way rule, as for an ancestor; conflicts stay conflicts. Other commits raise
      `LineageError` from the new `Error::NotInHistory`, whose message names the failed condition
      (the former message came from the ancestor lookup and named the versions the other way
      round).
    - **The search.** Every link leads to an older commit, which has a smaller sequence number,
      so a heap ordered by sequence number visits the contained versions newest first, each once
      (a version reached through several links comes out several times in a row and is skipped),
      and nothing older than the commit; a chain of parents is walked without heap operations.
      The cost is the number of contained versions newer than the commit, and no hash order is
      involved. Reverting an ancestor costs what it cost before (within 0–7%); finding a commit
      merged 5,997 versions back took 25 µs ([performance](performance.md#revert-of-merged-commits-05)).
    - **Memory.** A merge keeps the merged version's metadata (its deltas, not its graphs) alive
      as long as the merge commit lives: 236 bytes per merged commit of one change in the
      measurement, and every version's metadata grew by one pointer. `Drop` unlinks parents and
      merge records iteratively; 250,000 nested merges are searched and dropped on a 256 KiB
      stack (release-mode stress test).
    - **Not persisted** (changed by 97). The record is not part of the commit ID, the snapshot
      format or a repository's objects: storing it would change the ID of every merge commit and the
      repository format. A history rebuilt from objects has no merge records, and its merged-in
      commits are undone with `apply_diff(diff(commit, parent))`, the same change set.
    - Rejected: a rule on content ("any commit of the lineage whose changes are present"), which
      still needs a way to find the commit, and a lineage-wide registry of versions, which would
      pin dropped branches (CHRONOGRAPH.md excludes registries that do) or, with weak links, make
      the answer depend on which handles a program keeps; merge commits with two parents, which
      would change every ancestry query, path, lowest common ancestor and the commit-ID format;
      accepting every commit of the lineage, since undoing a change the snapshot never received
      is a cherry-pick of its inverse, which `apply_diff` already offers explicitly.
    - The Ontology Studio's undo is plain `revert`, and its Undo box offers exactly the commits
      that the branch's head contains, found by following the recorded parents and merged
      versions as the engine does (apart from the root, which has no parent to go back to).
74. **Resilience Lab replays: every state computed at build time, played back by the page (issue
    #270).** The lab's page showed only results: a map of the day of an event, a small chart of its
    recovery, tables. Nobody could see goods flow, lanes break and repairs bring the goods back,
    which is what the model computes. The page now plays events, whole years, the network's history
    and the plan along a time axis.
    - **Where the states come from.** The build computes them with the installed package, and the
      page interpolates nothing but the time: between two commits nothing changes. An event is a
      chain of commits with the days as timestamps, so the network of a day is `as_of(day)`, which
      the build asserts for every state. The page never shows a number that is not in the report.
    - **Years.** Single events do not show how often anything happens. A year is a compound Poisson
      draw from the stratified sample at its annual weights, so the simulated years agree with the
      expected annual loss by construction, and the tests hold their mean to it. The years shown
      are percentiles of 10,000, not picked by hand. Damage of different events overlaps: the state
      of a day is the intact network under the union of what is still broken, reached from the
      previous day with `apply_diff`, which repairs and breaks in one commit.
    - **Goods.** `MaxFlow` exposes the value and the minimum cut but no flow on single edges (it does since
      decision 133), since an incremental update may end with another maximum flow than a fresh build. The replays route
      every state from scratch as a minimum-cost flow over the transit minutes with an overflow arc.
      That picks one maximum flow by a rule that can be stated (the fewest pallet-minutes), and
      checks the index with another algorithm on every state shown.
    - **What the page adds.** The order in which lanes break within a strike follows the event's
      footprint, and the dots have a constant speed. Both are drawing, and the page says so; the
      model applies an event as one commit.
    - **Size.** Goods are stored as changes from one state to the next, and only for 63 events and
      the three years. For every other event the report has the checkpoint at which each element
      comes back, one digit per element, from which the page replays it without goods. The report
      grew by half, to 167 KiB compressed.
    - **Structure.** `timeline.js` turns the report into timelines, states and captions and touches
      no DOM, so Node.js tests it on a report small enough to check by hand and, before each
      deployment, on every event of the real one. `player.js` owns the clock, the time axis and a
      canvas over the SVG map: moving some thousand dots as SVG elements would restyle the document
      on every frame.
    - Rejected: running the simulation in the browser on the WebAssembly build (6 MB to load, no
      `min_cost_flow` in its protocol, 0.16 s per state for the goods, and the same results);
      exposing the flow of the incremental index (it would make results depend on the update
      history); a recorded video (no scrubbing, no second network, no figures to read); animating
      the recovery checkpoints that the report already had (no goods and no years, the two
      things that make the network's behaviour visible).
75. **CI asks for one macOS runner, and starts again only what never started.** A CI run had five
    jobs on `macos-latest`. From the evening of 2026-12-21 (UTC) on, GitHub had too few macOS arm64
    runners: 15 first attempts in a row lost between two and five of these jobs to "not acquired by
    Runner of type hosted", 44 of 75 jobs in all. Every run was red, whatever its tests said, until
    someone had started those jobs again, up to three times.
    - **One job.** The native checks and the dist profile for all four interpreters run in one job
      now, so a commit needs one macOS runner instead of five. The job does everything the five
      did, except that the source distribution is built for one interpreter instead of four; the
      Linux and Windows legs build it for each. `tests/scripts/test_ci_matrix.py` holds the job to
      the native job's commands and to every wheel family, and refuses a second macOS job.
    - **A narrow retry.** One job is not enough: of twelve attempts with a single macOS job waiting,
      ten got a runner. A small workflow looks at every failed run. If all its unsuccessful jobs
      ended without a single step, it starts them again, at most four times: GitHub also reports
      the end of an attempt that a workflow's own token started, so each attempt can lead to the
      next (observed with five probe jobs in run 51332798811, of which one needed a second
      attempt). A job that started and failed is never repeated: retrying real failures would hide
      flaky tests. It does nothing when the branch has a newer run, which the older one would
      cancel (both are in one concurrency group).
    - **A workflow of its own.** Jobs can only be started again once their run is complete. Inside
      `ci.yml` the macOS job would have waited for the full profile, which takes over an hour; in
      `macos.yml` the next attempt begins as soon as the last one has failed to get a runner.
    - Rejected: dropping macOS from the checks (they are the only evidence for a supported
      platform); `continue-on-error` (hides real failures); Intel runners (not the architecture of
      the wheels); running the legs one after the other as separate jobs (each would need its own
      runner).
76. **A live stream, and histories that can end (0.5, #271).** The demos showed graphs that change once
    a day or when somebody clicks. What the design is for is the opposite: a graph that changes all
    the time, an exact answer in every version, all of the past still there, and branches next to the
    live line. Constellation shows that on a network that never holds still, at the speed of the
    visitor's machine.
    - **Why satellites.** The changes are not invented: orbits and the speed of light decide when a
      link comes, goes or gets longer, about 1,700 times per second. And the network has a closed
      form, so that a test can compute the graph of any moment without the library. Road traffic,
      payments or robots would have needed a generator of random changes, whose output proves
      nothing, or data that cannot be shipped.
    - **What a change is.** Latencies change continuously; a version per change needs a unit. They are
      rounded to 20 µs, which makes the graph a pure function of time: the same moment gives the
      same graph from wherever one starts, which branches from the past and the tests rely on. A
      threshold relative to the last value would make fewer versions, but its graph would depend on
      the way that led there.
    - **`without_history`.** Snapshots keep the changes of all their ancestors, 10 MB per second at
      this rate. A new root in the same lineage, which remembers only the number of the version it
      continues, bounds that in constant time. Indexes of exactly that version move across, because
      nothing lies in between; for others the changes are missing, and they are refused rather than
      rebuilt in silence. Versions on both sides have no common ancestor, so merges refuse them too.
      Rejected: serializing and loading (reads the whole graph, a new lineage, every index built
      anew); a limit on the length of histories (a snapshot would lose its past behind its owner's
      back); dropping old changes in place (snapshots are immutable, also in what they can answer).
    - **`advance`.** Three JSON calls per change take four times as long as the same work in one
      request. That request means exactly what the calls one by one would mean, which its test
      compares, and it reports what a caller would have read in between. Rejected: a binary protocol (a second
      format to specify, for the one microsecond of four that JSON costs) and threads (shared memory
      needs response headers that the hosting does not send).
    - **Three ways to keep a table.** The page does not only claim to be fast. It lets the visitor
      compute every table from scratch, and the network slows down; or refresh it every 15 seconds,
      and cities are cut off. The documentation says what the second comparison leaves out: orbits
      can be computed in advance, failures cannot.
    - **Structure.** `orbits.js` is the model and `network.js` the versions, branches and clock; both
      run in Node.js, where the tests compare them with independent computations. The worker owns the
      engine, so that the page stays responsive. The globe is WebGL 2 without a library: the GPU
      places the satellites from their orbital elements, and a route table is one small texture.
    - **No graphics card.** Then the processor draws, and it took the cores away from the engine: on
      four slow cores with Windows' software renderer, the network made 6,000 versions per second.
      The page now draws fewer pixels in at most 30% of the time, and the network makes 46,000.
    - **Memory per version.** The identifier of a commit, computed only for repositories, and the lists of
      attribute changes moved behind pointers, and the two times became one: 221 bytes instead of 270.
    - Rejected: a recording of a run (nothing to rewind to that was not recorded, no what-if, and no
      measurement of the visitor's machine); precomputed tables (the point is that they are not);
      merging the branch back (a failure is nothing to merge).
77. **The icon is one SVG file.** A chronograph is a stopwatch, and the library computes graphs: the
    stopwatch's ring carries nodes, and its hands are an edge that ends in one. The ring is time, the
    white nodes are versions, and the hands are the way to the version one asks about.
    - **On a badge of its own**, so that one file serves light and dark pages, tabs and the README. A
      drawing without a background would need two versions, and GitHub's README a way to choose.
    - **The same drawing at all sizes.** At 16 pixels it is still a stopwatch; a bolder drawing for small
      sizes was hardly better and would have to be kept in step.
    - **Few pictures made from it**: one for browsers without SVG icons, one for home screens (without
      round corners, which those cut themselves) and the card of shared links. `scripts/icons.mjs` draws
      them in a browser, so nothing needs an image library; each names the digest of the icon that it
      was made from, and the tests of the site compare it with the current one. The bytes cannot be
      compared, because the card's text depends on the fonts of the machine.
    - Rejected: a generated painting (no vector, no small sizes, and nobody can correct a line of it);
      nodes at four and eight o'clock (the feet of an alarm clock); a node under the crown (a head with
      a hat); hands at ten past ten (a face); a web app manifest (the pages are not an app to install).
78. **The documentation site is generated from the repository alone.** Thirty links in one row had grown
    into a header that covered the text, nobody could search 27 pages, and the parameters of 380
    functions were only in the stubs.
    - **The API reference is made from the sources**, not from an installed package: signatures from the
      stubs, which stubtest compares with the compiled module, and descriptions from the doc comments of
      the bindings, which become the docstrings. The site builder therefore needs no wheel, and a test
      compares the result with the installed package. The method and cost of an algorithm come from the
      tables of the library page, so there is one place to correct.
    - **The guide stays a guide.** `docs/python-api.md` explains the members by subject and runs as a
      test; the reference lists them. Generating Markdown into the repository would have put 380
      functions into every review.
    - **The search is a file and 200 lines of JavaScript.** The index (every section and every public
      name) is fetched when somebody uses the field, and nothing leaves the site. A hosted search would
      see what readers look for, and a library would be the site's first dependency.
    - **One header for the documentation and the demos**, put in by the builder where a page says
      `<!-- header -->`: the hand-copied ones had drifted apart.
    - Rejected: a documentation framework (its build tools and theme for what 300 lines do), and
      collapsing the thirty links behind a button (still no groups and no search).
79. **SPARQL updates write what differs, and answers follow the Recommendation to the letter (0.5,
    #315–#327, #340, #341, #344, #348, #358, #366, #371, #432, #433).** A review found 22 places where
    answers or updates departed from the text of SPARQL 1.1 or from the promises of our own page. These
    are the choices behind the fixes.
    - **An update writes the quads that differ (#341).** An operation comes down to a set of quads to
      delete and one to insert. A ground quad without an annotation is one parallel edge. For the
      others the update reads the part of the workspace that the mapping derives them from: the
      components of their blank nodes and the reifiers of their triples. It labels and folds that part
      with the code that loading uses, and writes the parallel edges that differ. The former path
      loaded the whole dataset again, which lost what RDF does not see and cost as much as the first
      load.
    - **Labels stay those of loading the result.** Equal content has equal snapshots only if a blank
      node gets its label from its component, however it came about, so an update renames the blank
      nodes of the components it changes. If copies of a structure go, the last copies take over their
      numbers. Rejected: labels that stay once given. That would be simpler, but a workspace would then
      differ from its own serialization, and diffs and merges between the two would show every blank
      node.
    - **What RDF does not see pins the labels.** Weights, attributes, nodes without triples and edges
      that are no triples stay where they are, and no document describes a component that has some. Its
      blank nodes keep their labels, and new ones connected to them are labelled as if those were
      constants. Rejected: moving the attributes to a node with a new label (whoever holds the node ID
      would lose it), and refusing such workspaces as `rdf::serialize` does. Triples next to the
      weights and attributes of a property graph are a legitimate use, and what an update has to say
      about triples does not depend on them. Queries do not refuse them either; a pattern is an error
      only if it reads something that is no triple.
    - **The index of hidden blank nodes travels with the state.** No adjacency list leads from a blank
      node to the triple terms that contain it or to the graph it names. One pass over the node IDs and
      edge keys finds these places. Persistent B+ trees keep them together with the state they
      describe, and the next update brings them up to date by what that state and the current one do
      not share. Only the first update that needs the index costs a pass. Rejected: a pass per update,
      and an index in every graph from the start (most hold no RDF).
    - **New blank nodes have labels that no data can have** until the update writes them (they contain
      a space), so nothing has to be searched for a free one. The results of queries keep valid labels,
      checked against nodes, triple terms, names of graphs and annotations.
    - **Nesting is counted, length is not (#432).** At most 128 levels, all constructs together, as in
      the other languages. What repeats without nesting (sums, groups with thousands of elements) is a
      list in the tree, not a chain of nodes, so it costs no stack in any phase.
    - **A solution has an identity (#318).** `BNODE("x")` is one blank node for one solution, whatever
      expression asks for it, and equal solutions are different ones. A number that filters,
      assignments and sorting keep and joins renew says which solution a row is.
    - **`EXISTS` substitutes, also into subqueries (#433).** The values of the solution at hand take
      the place of the variables in the whole pattern, projected or not, which is the literal reading
      of section 18.6. Those of `MINUS` inside are constants then, not shared variables.
    - **Estimates depend on the content only (#320).** The planner used the index of edge keys if an
      earlier query had built one, and so the order of solutions without `ORDER BY` depended on the
      past. An estimate now reads the index only where the scan that follows needs it anyway.
    - **Merges rename only what is shared (#322).** The RDF merge of several `FROM` graphs keeps blank
      nodes of different graphs apart. Only those that two graphs share get new labels, so that a
      result still names nodes of the snapshot wherever it can.
    - **Counts and random numbers belong to the request (#325, #358).** `deleted` and `inserted` are
      the net effect of each operation, summed. `RAND()`, `UUID()` and `STRUUID()` are one sequence for
      all operations.
    - **Oracles.** rdflib shares some of these mistakes, so section 18.4 is transcribed as Python for
      the multisets of paths, and updates are compared with sets of quads that are loaded afresh. The
      harness of the W3C suite now compares the variables of a result too (#371).
80. **Documents and patterns that somebody else wrote (0.5, #343, #345, #360, #361, #367, #368,
    #428–#431).** RDF documents and regular expressions come from strangers. What they contain must
    not end the process or take its memory, and must not be confused with what is there already.
    - **The pattern compiler has no tree.** It emits the program as it reads, with the open groups on
      a stack of its own, so nothing recurses and the limit of 128 levels does not depend on the stack
      of a thread or of WebAssembly. A counter in the recursive parser came first, and a debug build
      still overflowed 1 MiB at 128 levels.
    - **A replacement pays for the groups it uses.** The matcher finds all matches in one pass and
      carries only the positions that the replacement names, at most 16 MiB of them (since decision 103
      also those of matches that are not certain yet). Positions of all
      groups for every instruction, the usual way for such an engine, let 48 KB of pattern ask for
      37 GB. Rejected: a limit on the number of groups (it would refuse harmless patterns).
    - **The text of the Recommendation decides about `$01`.** It takes all digits after the `$` as one
      number, so this is group 1. Saxon reads it so only for patterns with more than nine groups;
      following it would have made the meaning depend on the pattern.
    - **What is written can be read.** The parser counts brackets and triple terms together, and the
      writer now asks how deep the parser will find itself: a blank node that would nest too deep
      gets its label. For the same reason `rdf:reifies` is no attribute key: the annotation would come
      back as something else. Rejected: a higher limit for the reader (documents that other programs
      write would still end somewhere, and the writer would have to know where).
    - **An append is the RDF merge.** `append_into` gives the document's blank nodes new labels, and
      the workspace then holds what `load_into` of the merged dataset gives: the result depends on the
      statements, not on the way they came. Two annotations of one triple stay two reifiers, because
      uniting their attributes would invent a statement and choosing one would lose the other. At
      first every append read the whole workspace for this; the writer of SPARQL updates (decision 79)
      looks only at the blank nodes and annotations that the document concerns, so appends use it.
      A document that is much larger than the workspace takes four times as long as loading it.
      Rejected: choosing the way by size (a workspace with labels of its own would be relabelled or
      not depending on the size of a document), and leaving out blank nodes that seem to say nothing
      new (nobody can tell from outside whether two persons with one name are one).
    - **A new blank node has a label that occurs nowhere**: reifiers, `BNODE()`, templates and SHACL
      reports ask about nodes, the inside of triple terms and names of graphs. The first query that
      creates a blank node on a version therefore reads its edges once. Rejected: random labels
      (results would differ between runs) and a reserved prefix (documents may use any label).
81. **Shapes graphs are checked by the letter, ontologies are merged as RDF merges them, and indexes
    read the graphs they are given.** A review found the same habit in SHACL and the ontology toolkit:
    where an input had several readings or none, the code silently took one, and a gate passed.
    - **Every syntax rule, for every shape.** A property path with one member or two operators, a
      second `sh:minCount`, a class that is a string: SHACL calls such a shapes graph ill-formed and
      wants a failure. The rules of the Recommendation's appendix B decide, also for shapes that no
      target leads to and for deactivated ones, because a library of definitions is checked before
      anything uses it. What we reject beyond the W3C's shapes graph for shapes graphs (a literal in
      the place of a shape, a negative count, an invalid pattern, recursion) has no meaning, or none
      that SHACL defines. A deactivated shape ends a recursion: every node conforms to it. Rejected:
      warnings, which nobody reads in a pipeline.
    - **Changed results are counted, not reports.** `inserted_results` and `removed_results` are the
      difference of two versions as multisets, however the second one was computed; before, a
      rebuild reported everything that stayed as removed and inserted.
    - **An RDF merge, not a union.** Stable labels are hashes of content, so equal labels in two
      documents mean equal descriptions, not the same thing. Under simple entailment the union says the
      same as the merge, but it has fewer nodes, and labels that programs chose mean nothing at all.
      `integrate` and `repair` therefore keep blank nodes apart, with the copy numbers a parser would
      give. In one lineage a node of the last common version is the same node on both sides. The
      price: integrating two releases of one ontology doubles its anonymous axioms. That is what
      `load_into` and `merge` are for.
    - **Evidence is never dropped.** A class and a property correspondence of the same IRIs are one SKOS
      triple. `integrate` refuses them if their confidences or matchers differ. Rejected: a reifier for
      each (whoever reads the attributes of the edge would find none, for a rare case), and keeping
      the more confident one (that is the caller's choice).
    - **A selection of graphs is one RDF graph.** `rdf::Graphs` is the default graph, a named graph or a
      union, in which a triple counts once. The reasoner filters where it loads the snapshot, not with
      a rule of its program: a rule would load every graph, and a removal in any of them would
      rebuild under the conservative policy. Inferred triples go where the reasoner reads; a union
      needs a target. Rejected: copying the selected graphs into a snapshot of their own (a new
      lineage, so nothing to update), one index per graph (entailments and shapes cross graphs), and
      "all graphs" as the meaning of no selection (`None` is the default graph in the whole API).
      With this, the reason of decision 72 for keeping the cases of the Studio in the default graph
      is gone; the Studio stays as it is, because its story needs no second concept.
82. **Datalog: results that do not depend on the way to a version, and limits instead of a crash**
    (review of 59c0f32: #328, #329, #336, #337, #342, #355, #359, #364, #434, #435). Corrects and
    extends decision 65.
    - **A sum is a wrapped 128-bit integer and the number of times it wrapped.** Checked addition gave
      up at the first overflow on the way, and the order of the additions follows from the history of
      the index, so an updated index and a fresh one could disagree. Now only the total has to fit, in
      constant space. Rejected: adding in the order of values (a sort per group, and a total that fits
      can still overflow on the way) and big integers (the same answers, with allocations).
    - **A string test is true, false or neither.** Without two strings it is neither, and the literal
      fails with or without a negation, as documented for every expression without a value. Otherwise a
      rule that excludes records by their text admits those whose conversion failed.
    - **Depth is limited, length is not.** At most 128 levels of parentheses, calls and signs, counted in
      one place of the parser: the common limit of the languages. A chain of operators is one node, and
      the filters of a body run in a loop. Its atoms, negated atoms and aggregates are limited to 128
      too, because each has a join plan of its own over the whole body, and a join recurses once per atom.
    - **The conservative policy looks for deleted facts, not for edits.** A `label` that the `labels` still
      provide, or an edge without attributes under a program that reads `eattr`, deletes nothing. The
      check stays commit by commit: a fact that a later commit brings back was deleted.
    - **How much changed is counted before deciding how to update.** It is a property of the two versions,
      so an update that rebuilds, at once or over its budget, reports the same number as one that does
      not. SHACL and standing queries follow the same rule.
    - **The dictionary counts the uses of its values and gives free IDs out again**, so an index is as
      large as its facts, however long the stream it follows. An update reads two versions under one
      dictionary; an ID that is free in the version it starts from occurs in none of that version's
      facts, so reuse is safe. Rejected: rebuilding a dictionary that is mostly dead (now and then an
      update as expensive as a build) and IDs that only grow (the vector and the 32-bit IDs run out).
    - **Explanations are numbered after the search**, so that every step comes before all of its premises,
      as documented, and the list read backwards is a proof. Rejected: documenting the exception.
    - **Integral floats keep their type in JavaScript** where values are sent back: a fact to test or to
      explain, rows that a feed applies to. The results of `query` stay plain numbers.
    - **`quad(S, P, O, G)` is a relation of its own.** `triple` keeps the whole key, on which the
      reasoner's rules rely. `""` is the default graph, since no graph has an empty name. `quad` is not
      reserved, because programs that have nothing to do with RDF may use the name for their own facts.
83. **The query language keeps its promises on every graph (0.5, #330–#332, #346, #347, #351–#354, #365,
    #369, #438).** A second review found statements whose outcome depended on what the graph held, on the
    order of rows or on the length of their text, although the page said otherwise.
    - **Nesting is counted in one place, and nothing else recurses.** 128 levels, as in the other
      languages; the 129th is a syntax error at its position. Operators of one precedence are one node of
      the tree, however many there are, chains within chains wait in a list, and the matcher and the
      pipeline of clauses keep stacks of their own, so conditions and scripts that a program writes have
      no limit. The worst combination of constructs at 128 levels takes 565 KiB of the 1 MiB that Windows
      and WebAssembly give. The matcher of standing queries still recurses, once per step: beyond 128
      steps they are recomputed.
    - **What is wrong with the text is an error before the data is read**: aggregates where there are no
      groups, `type` in a property map, something that `DELETE` can never delete, on an empty graph too.
      Type errors still wait for a row.
    - **An aggregate reads the rows of its group, everything else in `ORDER BY` the columns.** `query` and
      the standing queries had disagreed about `RETURN m AS n, count(*) ORDER BY sum(n.v)`; the rows are
      what an aggregate goes through in the items, too.
    - **A relationship is its two ends and the time.** The graph has no IDs for relationships, so a deleted
      one and the one created after it between the same nodes looked alike. The working copy numbers its
      deletions, and a row knows how many there were when it was bound.
    - **The weight is no attribute, also where that is inconvenient.** `MERGE` compares it, because it
      writes it, and copies between relationships leave it alone. `r.weight` and `MATCH ()-[{weight: 3}]->()`
      still read an attribute of that name: making them read the weight would change queries on graphs
      that have one.
    - **Replacing the properties of an element assigns all of them**, those that the map leaves out to
      null. Two rows with different maps therefore always conflict, and never add up to a third one.
    - **`DELETE` takes lists**, which openCypher does not. The page had promised it, and the trail of a
      variable-length relationship is a list.
    - **`avg` is exact and rounded once**, with the integers and fractions of the linear programs, and
      strings become integers digit by digit. Scaling the values first would only have avoided the
      overflow, and the result would still depend on their order.
    - **A scenario of the TCK that expects an error passes with that error, in its phase.** Any error had
      been enough, so an unknown function hid what the scenario was about. 535 of 637 scenarios pass
      instead of 540, and the runner proves on itself that a wrong error fails.
    - **Two interpreters.** The one that checks random statements shares no code with the engine and
      now has `FOREACH`, `WITH`, `MERGE` of relationships and copies between elements; each of the errors
      above that it can express makes it fail.
    - Rejected: a thread with a large stack for deep statements (WebAssembly has none), a limit on the
      length of statements (it refuses harmless ones), and refusing lists in `DELETE` (the documentation
      was the better behaviour).
84. **Nothing of a failed operation stays, and work follows the change (0.5 review of the core
    engine).** Most of its fifteen findings had one pattern: an operation did, kept or reported more
    than its own change explains, because of what a failed attempt, another branch or an older
    version had left.
    - **A failed operation takes its IDs back (#294, #370).** Handles belong to the whole lineage, and
      edits need them before anyone knows whether the operation succeeds. The IDs that a transaction
      interns are therefore *tentative*, and it holds a claim on each. Success keeps them. Failure
      removes those that nobody else claims or has interned for good, and the next new IDs get their
      handles. No version outside can contain such a handle, because versions get handles only by
      interning, which would have kept the ID. Rejected: interning at the commit (later operations
      of a SPARQL request read what earlier ones wrote, so every structure would need two kinds of
      handles); cutting off the end of the table (another thread may have interned after it);
      counting the versions that use an ID (a cost for every edit and every dropped version).
    - **One batch of parallel edges (#302, #390).** `add_parallel_edges` means the calls of
      `add_parallel_edge` that it replaces: the same keys, edges and first error, but nothing is left
      after an error. The parallel edges of a pair are one attribute value, so `k` calls write
      `1 + 2 + … + k` of them and the batch writes `k`. A single call is a batch of one, which leaves
      one set of rules. Rejected: a persistent map per pair (another storage and file format, for
      pairs that rarely have more than a few edges); a batch per pair (every importer would have to
      group its input, and would report the wrong error first).
    - **Ordering by ID costs a version only its own IDs (#278, #410).** The table of ID ranks is
      extended to the largest handle of the version that needs it, not to all IDs. A version with
      fewer nodes than a quarter of that range sorts them itself. Rejected: new handles for small
      branches (equal handles across a lineage are what diffs, merges and shared storage rely on); a
      structure that keeps all IDs in order (a cost for each new ID, while most versions never ask).
    - **Back from the newer version (#273).** A version is newer than its ancestors, so of two
      versions the walk to their common ancestor always continues from the newer one. It ends where
      the histories meet or one of them ends. The former walk by depth crossed the whole history
      before a `without_history` cut, whose root has depth 0. Rejected: links to more distant
      ancestors (memory in every version, which decision 76 cut down, for walks that read every
      change on their way anyway).
    - **A flow solved from zero is a rebuild (#279).** `incremental` tells that the previous result
      saved work. A solver that starts from a flow of 0, because that was the previous one or removals
      cut all of it, does what a build does, and the index reports a rebuild with a reason. Value and
      cut are the same either way. Rejected: a threshold on the part of the flow that was lost (a warm
      start can need more phases than a build, so no threshold would mean anything).
    - **From the cheaper end of a removed edge (#295).** The search for another connection expands one
      node at a time, on the side that will have read less. Removing the only edge to a small part
      costs at most twice that part. The strong components index shares this search. It first tries to
      repair its certificate, which it would lose otherwise, but stops at half of the budget, because
      only the search can avoid the list of a hub. Rejected: the smaller frontier (a hub and a leaf
      both start as a frontier of one node); one entry from each side in turn (the same bound with
      more state).
    - **No public persistent map for extensions (#291).** The example histogram copies one entry per
      distinct degree when a degree changes. The guide says so, and how to split a larger state. A
      public map would be an interface to keep for good, for one example of at most `2√m + 1` entries.
85. **Repositories: commits are compared by ID, peers are not waited for, and a collection asks nobody
    for a lock (issues #275, #290, #293, #296, #426, #427, #442, #443, #446, #447, #448).** A review
    found writes that undid what others had written, clients that a server could keep busy forever,
    and commits that nothing could ever delete.
    - **Commits are compared by their IDs.** A commit can have several versions in memory, so
      `publish` could not see that the base of a stale snapshot was already in the tip, and replayed
      it: what others had removed came back. Now each attempt replays the commits after the newest one
      that both histories hold, starting from the snapshot given. A ref that was deleted meanwhile
      stays deleted, and `publish` says so: only the caller knows whether the deletion was meant for
      that work, too.
    - **Ref names are exact, and one spelling keeps out the others.** Windows and macOS put `MAIN` and
      `main` into one file. Names are compared exactly everywhere, and on every platform a ref cannot
      be created beside one that differs only in case, so that a repository can be copied anywhere.
      Existing pairs keep working where they can exist.
    - **A clone checks every move before the first one.** The moves themselves stay atomic one by one.
      A transaction over several refs would need a journal that every writer respects, older versions
      included.
    - **Nobody waits for a peer that only pretends to work.** One waiting time covers a request, and
      bytes moved earn time back, so large transfers are not cut off and single bytes buy nothing.
      Listings may not repeat a commit, walks along the parents notice circles in constant space, and
      framing is strict because proxies disagree about contradictory lengths. `serve` without the
      token it was told to use exits, and a read token gives readers nothing that can write.
    - **Garbage collection and writers watch each other instead of taking turns.** Each side first
      leaves something that the other can see and only then looks: a writer its temporary file, a
      collection the new names of what it wants to delete. So one of them always notices the other. A
      crashed collection holds up no writer, a crashed writer holds up a collection for the lock
      timeout at most, and readers never wait. The unit tests run every kind of writer against a
      collection in every order of up to two switches, and stop the collection at every step.
    - **Two rules came from tests under load.** Commits are copied out of the trash, never moved,
      because a writer that hangs could move one back after its ancestors are gone. And on Windows,
      renaming and deleting first open the file by its name, so a deletion can hit a file that a
      writer has just renamed; the collection therefore opens temporary files exclusively before it
      deletes them.
    - **The age of a commit is the time since its last use.** Storing it again, fetching it, or a ref
      that lets go of it sets its file's time. The minimum age, an hour by default, is only for
      commits that somebody holds by their ID; what refs reach is safe without it.
    - **A shorter history is another history.** An ID covers everything before a commit, so
      `compact_ref` makes the last commits again on a new root, with new IDs. Histories with a missing
      beginning would keep the IDs, but nobody could check them any more, and `log`, `is_ancestor` and
      replication would all have to deal with the gap.
    - Rejected for collections: a lock shared by the writers (a collection reads the whole repository,
      and one that crashed would stop everybody); a grace period alone, as in Git (a writer that
      builds on an old commit can still lose it between the last look and the deletion); locks of the
      operating system (they need Rust 1.89, and network file systems treat them differently);
      collecting by itself after some writes (deleting is a decision). Rejected for names: folding
      their case (it changes what existing repositories mean), and refusing only where the file system
      ignores case (a repository from Linux could not be cloned on Windows).
86. **Rounding may blur a result, but not decide it.** The review of the algorithm library found a
    common cause of seven wrong answers: an algorithm subtracted or compared numbers that rounding had
    already changed. Weights are `u64`, so those that meet in one sum can differ by nineteen orders of
    magnitude.
    - **Comparisons are exact.** Bellman–Ford, Johnson, the assignment problem, and Dijkstra on large
      whole numbers compare sums of integers that count the lowest bit of any cost, in the narrowest
      of five widths. Rejected: scaling the costs (it rounds the small ones away) and tolerances
      (what is noise in one graph is the difference in another).
    - **Nothing is subtracted that need not be.** The Laplacian's eigenpairs come from an elimination
      that only adds, multiplies and divides nonnegative numbers, and from one-sided Jacobi rotations,
      which keep relative accuracy. The resistances, Kemeny's constant and the matrix exponential
      follow the same rule. On graphs of 100 to 800 nodes the eigenpairs take up to twice as long as with
      the former solver, and Kemeny's constant, which needs none any more, a fifth of the time or less.
      Rejected: refining the small eigenpairs of the matrix afterwards, since a light edge next to a
      heavy one is no longer in the matrix at all.
    - **Large counts are computed modulo primes.** The number of spanning trees needs as many primes of
      62 bits as an estimate without subtractions says. Rejected: elimination with big integers, whose
      entries grow to the size of the result, and a determinant in floats, which cancellation spoils.
    - **One set of bits.** Exponentials, logarithms, cube roots, sines and cosines are written in
      operations that IEEE 754 fixes, because one different bit can swap two nodes or change a random
      choice. For the same reason nodes with equal coordinates in a spectral ordering are found by a
      bound on the errors: sort first, then sort each run of neighbors within the bound by ID, which
      no pairwise comparison with a tolerance could do consistently. Rejected: rounding the
      coordinates (equal ones can lie on both sides of a boundary) and a crate for the functions (the
      core has no dependencies).
    - **A repeated eigenvalue has one Fiedler vector**, the projection of the first node. The
      alternative was to document that the vector is arbitrary, and with it the ordering of every
      cycle and complete graph.
    - **Path lengths add up as in Python**: whole numbers exactly, other costs as floats. A correctly
      rounded sum would differ from NetworkX in the last digit.
    - **A\* keeps expanding nodes again** when an estimate is not consistent, and the page on the library
      says what that can cost. Martelli's variant bounds the work, but it overrides estimates that
      are too large, which callers use on purpose to find a good path sooner.
87. **Results hold over the whole range of the inputs that the documentation admits.** A review found
    linear programs, statistics, random graphs and layouts that were right for ordinary numbers only.
    Each was repaired at its cause, not at the value that showed it.
    - **Floating point proposes, exact arithmetic answers.** The guiding simplex may fail in any way
      but three: panic, change a result, or cost much more than the exact solve. So it stops at the first
      number beyond the range of a float, and its basis is dropped; it has a limit of pivots that grows
      with the program; and after a degenerate step it reads all columns, because partial pricing had
      made it cycle up to that limit. Rejected: scaling rows and columns first (it moves the limit of
      the range and does not remove it), and a limit of time (the pivots would depend on the machine).
    - **Differences come before rounding.** A correlation depends on differences only, so weighted
      degrees are summed and subtracted as integers and values are taken relative to the first one.
      Rejected: rational arithmetic for all of it (the root is rounded anyway) and compensated sums (the
      digits were lost before the summation). Likewise `modularity` multiplies shares of at most 1 and
      the resolution last. Louvain does so too, in the order in which it had added up its gains, so
      that the default resolution gives the same communities as before.
    - **Random graphs have the distribution that their name promises**, which the tests compare with the
      exact one on small graphs. `powerlaw_cluster_graph` draws by degree and joins distinct nodes.
      `random_regular_graph` pairs edge ends as before, then switches random pairs of edges, four times
      for each edge: the uniform distribution is the only one that this leaves as it is, and on all
      graphs of up to 8 nodes the distance from it is then below one in a million. Dense graphs are
      complements of sparse ones. Rejected: the complement alone (among the 4-regular graphs on 7 nodes
      it is further from uniform than the pairing), and pairing until no edge has to be paired again
      (uniform, but it succeeds once in `exp((d^2 - 1) / 4)` times). Both functions give other graphs
      for a seed than before.
    - **Isomorphism does nothing twice.** Colors are refined class by class instead of in rounds, the
      matching order comes from a heap, and a node starts at the first candidate that its predecessor of
      the same kind did not have to skip. The first match of a star or a path takes nearly linear time;
      the mappings and their order are the same as before.
    - **Sizes are checked before the work**, for operators as for generators, and layouts return finite
      coordinates or an error, whatever the graph.
88. **What crosses the Python binding is checked, copied and named.** The native classes kept their
    contracts, but the Python classes, the results and the options that grew around them in 0.5 each
    broke some: a caller could change a cached result, a truth value decided whether arguments counted,
    `save(3, path)` wrote a file, and most integers out of range were no `ChronographError`.
    - **Lists and dicts belong to whoever asked.** Whatever an object of the library returns is new, so
      no reader can change what the next one sees. A standing query keeps its result only when nothing
      in it can be changed; the native code knows that when it converts the rows. The price is a copy
      per access of a property such as `LinearProgramResult.x`, which the documentation says. Results
      that are plain data (`QueryResult`, `PageRankResult`) are made per call and never kept.
    - **One reader for numbers** (`arg.rs`), which names the argument. A number that the native type
      cannot hold is a `LimitExceededError`, also a negative size: the range belongs to the type, while
      `InvalidValueError` says that a representable value makes no sense. `True` is no number, as it
      never was a weight. The reader asks whether an int converts, not which exception PyO3 raised:
      that depends on the ABI of the build, and the free-threaded one differs.
    - **Types before effects.** Python methods of the same name do not make a snapshot, so `save` and
      `to_networkx` ask for the class before they touch a file or import NetworkX. `None` alone means
      that an optional mapping is absent. Items of an iterable are converted before the next is asked
      for, because a generator may reuse its buffer.
    - **Annotations hold at run time**, without importing NetworkX: `nx.Graph` in them is a protocol of
      what `from_networkx` needs.
    - **Integers have no limit of digits here.** The interpreter's limit is a setting of the process and
      stays as it is. Long integers go through `Decimal` or in groups of digits, and a `repr` gives the
      size of a long number.
    - **The signatures are the tests.** `tests/python/test_arguments.py` calls everything in the API
      reference with arguments made from the annotations, and then with wrong ones, so that a new
      function is covered when its stub is written.
    - Rejected: read-only containers (a list that raises on `append` is no list, and existing code
      sorts what it gets); copying `PageRankResult.scores` on every access (a loop over the scores would
      take quadratic time); raising the interpreter's digit limit during a call (it is global to all
      threads); accepting whatever has the right methods in `save` (an `int` has `to_bytes`).
89. **A check looks at what it names, and a package stands on its own.** The review of 0.5 found checks
    that passed without looking (a fingerprint without files, a benchmark that compared a replacement,
    metadata that was searched for words) and packages that needed the repository around them.
    - **The fingerprint is a list of inputs, and a test knows the rest.** Names below the checkout and raw
      bytes decide, so the place, the operating system and the case of names do not. Everything that git
      tracks would have been simpler, but then writing a result into `STATUS.md` would outdate it, and a
      source archive has no git. Instead a self-test sorts every tracked file into the inputs or the few
      that nothing reads. Line endings count: 74 files of the W3C suites have CRLF on purpose.
    - **The core crate is published as its directory is**, with the vendored suites that its tests read, and
      the dist profile runs all its tests from the packed archive. Rejected: leaving the conformance tests
      out of the package (who packages the crate for a distribution could not check it, and other tests read
      the same data), and a crate of its own for them, which would have to be published or left untested.
    - **PyPI gets a page of its own.** Relative links are right in the README: they follow a branch or a
      fork. On a registry they are dead. `python/README.md` is short, has absolute links and names no
      version. Rejected: absolute links in the README, and rewriting it while building, for which maturin
      has no step and which would put a page into the package that nobody has read.
    - **Vendored suites change as a whole.** The refresh takes files only from a clone whose files are
      those of its commit, prepares the new suite beside the old one and exchanges them by renaming.
    - **A benchmark writes nothing until everything is measured and compared**, and compares the objects
      that it timed, before it releases them. Constellation's reference is not the engine: the orbits give
      the links of any moment, and Dijkstra's algorithm in JavaScript the routes. Comparing every version
      would take more than a hundred times as long as making them, so the performance page says which are
      compared.
    - **`chronograph.typing`** has the types that annotations need, defined once and at run time; the stubs
      import them. The package does not import it, because the name would hide the standard library's after
      `from chronograph import *`. Rejected: 25 more names in `chronograph` itself, and names that exist
      for type checkers only (`typing.get_type_hints` cannot resolve them).
    - **Where the documentation says which version this is, a check compares it**, and `SECURITY.md` does
      not say it: the same sentence had been wrong in two releases.
90. **A rejected request leaves no trace, and a form can name every value.** The review of the
    WebAssembly build and of the Playground found one weakness in many places: something was lost or
    changed on the way, without a word.
    - **Rejected requests are taken back, not checked in advance.** A branch interns node IDs and takes
      version numbers from its lineage. Both outlived a failure, and they matter: budgets follow the
      number of known IDs, so a later update chose another path. A session owns every object of its
      lineages, so a savepoint per request can note the length of the table and the next number, in
      constant time, and return to them once everything that the request made is dropped. Rejected:
      validating first (a long edit list, a statement or a stream fails late by nature, and each new
      operation would have to know the rule), and a private table for every branch (each lookup in the
      core would pay for it).
    - **A NaN keeps its bits** in a `Float64` object, the wrapper's form for what a JavaScript number
      cannot hold. Rejected: one NaN for all (the snapshot format and the digests of Python and Rust
      tell them apart, so a change set would not replay).
    - **`typed` is an option of the request.** The engine tells `1.0` from `1`, JavaScript does not.
      Results stay plain numbers, with which programs compute; whoever sends attributes back or shows
      their type asks for it. Rejected: typed results for all (every caller would have to unwrap them).
    - **One notation for IDs and keys.** A field takes the text as it stands, spaces included, and a
      text that starts with a quote as a JSON string. So every string can be entered, also the empty
      one and one with a line break, and the page shows it in the form in which it can be entered.
      Rejected: trimming (it names another node), and quotes around everything (nobody should need JSON
      for `Tokyo`).
    - **The last request wins.** A file that is still being read yields to the next request, and to work
      on the current graph. Rejected: locking the page meanwhile, and asking whether to replace it.
    - **The graph is one stop of the Tab key**, a list box in which the arrow keys, Home, End and the
      first letters of an ID go from node to node. Two lists beside it name a node or an edge as well,
      also on a touch screen, which has no Shift key. Rejected: a stop for every node (hundreds of
      them before the next control).
    - **A multigraph is drawn as the algorithms see it**, one edge per pair with the smallest weight and
      the number of edges behind it; the edges themselves are in the forms and the inspector. Rejected:
      a curve for each (results refer to pairs, so there would be nothing to mark).
91. **The parts of a demo's page tell one story.** The review of the three demos found pages that
    contradicted themselves: routes of the past beside a counter of the present, a branch that had moved
    beside the version before, versions that were counted and could not be opened, figures that were
    zero for some formats only. In each case two parts of the page derived the same thing in two ways.
    - **Constellation numbers its versions.** A moment stands for the last version of its microsecond, and
      changes share microseconds. The worker writes down in 11 bytes what made each version, and
      `as_of` and `parent` lead from there to it. Rejected: a handle for every version (half a million
      snapshots); a clock with more digits (the model has none to give); the engine's version
      identifiers (they are opaque, and a history that was cut has others); saying "moments" instead
      (one version per change is what the page is about).
    - **A route table that is refreshed every 15 seconds is a function of the version.** It is due at
      multiples of 15 seconds of the network's time and is computed from scratch, because a table that
      followed the changes can keep another of two equally fast routes. The log says what it is worth at
      a version. Routes, counter, globe and timeline read that one table. Rejected: a recording of
      what was on display (nothing for the time before the mode was chosen) and exact routes with the
      counter hidden (the comparison is what the mode is for).
    - **The Ontology Studio records a commit whole or not at all.** All indexes follow first; then
      history, branch and indexes change in one step. A watched query that cannot follow ends there with
      its reason, and the commit stands: the data are as asked for, and only the query fails on them.
      Rejected: taking the commit back (nobody asked for that) and keeping a query that is behind (its
      rows would look current).
    - **What is made for the display has an owner.** The studio, not the page, holds the answer on display
      and lets go of it; what a computation needs only for itself is released on every way out. The test
      lets each call to the engine fail once and counts what is left.
    - **Values look like what they are.** Literals have quotes and their language, direction or datatype,
      numbers all their digits, and a switch shows an answer exactly. Rejected: exact terms everywhere
      (nobody reads tables of IRIs).
    - **The keyboard keeps its place.** A long list is one stop for Tab. A view is drawn anew after an
      action, and the focus goes to the same control, to what takes its place, or to the heading. Wide
      tables scroll in frames, which are stops for Tab only while there is something to scroll. Rejected:
      updating views in place (much more code for the same effect) and pages of their own for phones.

    The fourth review found places in the Resilience Lab where two parts still told different stories, or
    where a small report had not been thought of.

    - **A replay says what the report has of it (#643).** The *Replay* view explained dots of goods and red
      regions that miss deliveries, whatever it played. A run can leave out the goods of single events.
      Then the map has the customers that are cut off, and nothing of the 118 pallets a day that the
      remaining lanes could not carry. The *Events* view knew that. Legend, both views and the caption go
      by the one property of a replay that tells whether its goods are there. Rejected: routing the worst
      event of each hazard in every run (`--replay-per-kind 0` asks for the opposite).
    - **An event is harmless if both networks say so (#673).** What damages nothing leaves the goods as
      they were, so the page lets them flow on. It asked today's network alone. With other parameters an
      earthquake can hit nothing but a lane that the plan has added, and 50 pallets a day went over it for
      the 60 days for which it was cut. The day of the last repair on each network decides now, which is
      day 0 without damage. Rejected: goods on the network that was spared (the sentences about a replay
      would depend on the network on display); hiding the goods of failed lanes in the drawing (all others
      would still be those of an intact network).
    - **Everything is repaired when the last lane is (#674).** The map draws trunk and depot lanes, and
      those of the last mile are repaired unseen. The captions took a map without damage for the end of all
      repairs, 425 times in the shipped report and up to 23 days too early, and told of another repair
      afterwards. A state knows now whether anything is left to repair, and until then the caption says
      that local repairs go on. Rejected: drawing the last mile (two lanes for each of 1,282 delivery
      points); speaking of visible lanes only (whoever watches wants to know whether it is over).
    - **Years that share a bar have their names one above the other (#644).** The chart of the simulated
      years names the typical, the bad and the disaster year above the bar that counts them. With one or
      two simulated years they share a bar, and the names were written over each other. The chart grows by
      a line for each further name, so all bars keep their scale. Rejected: one label for the bar (as wide
      as three names, and the first bar stands at the edge of the chart).
    - **What `Params` takes, the command line takes (#657).** The page gives the command that makes its
      report again. From Python, a seed of 0.5 or a count of `True` made a report whose command was
      refused. Such values are a `ValueError` now, before anything runs, and so are wrong types, which
      ended in a traceback later. Rejected: turning them into integers (0.5 is no seed, and a report states
      what was asked for); a command line that takes more (the seed goes into integer arithmetic).
    - **What differs from run to run has one definition (#658).** The guide promised the same report for
      the same parameters, but for the timings. A version ID begins with the number of its lineage in the
      process, so a second run in a notebook has other IDs everywhere. The tests knew that and took both
      out before they compared. That function belongs to the lab now, `comparable`, and the guide names it.
      Rejected: IDs of the report's own (the page shows those of the engine); a new count for each run (the
      number belongs to the process, which may hold other graphs).
    - **A rate has the digits that it is right to (#670).** The weight of an event is a rounded product,
      and a rate is a sum of weights. Two typhoons that each come once in four years came
      0.49999999999999994 times a year, which is less than once in two years, so the two-year loss was the
      next one in the list. Of 117 sums that are a threshold by definition, 54 missed it. Rates have 12
      digits now, on both sides of the comparison: more than the model can tell apart, and fewer than the
      rounding reaches. A test compares them with exact fractions. Rejected: fractions in the lab (the
      weights of earthquakes are irrational, so a rounding would be left); a tolerance in the comparison
      only (the report's curve would keep the 0.49999999999999994, and whoever reads it the mistake).
    - **The chart has every step that the table knows (#669).** The report kept every second point of the
      exceedance curve, with five decimals, and the page drew steps between them: a 100-year loss of
      215,987 pallet-days above a table that says 249,494, and 41,035 instead of 47,850 with the plan. It
      keeps all of them now, 347 and 322, with the digits of their rates, and is 1% larger for it. The
      browser check reads the loss of every return period from the line that is drawn. Rejected: keeping
      the steps around the periods of the table only (between them the chart would be as wrong, and nobody
      would notice); calling the chart approximate (it shows a few hundred numbers).
    - **The map has the network whose goods it shows (#667).** It knew today's network only. In the
      *History* view a ferry was missing in the two quarters in which it still carried 489 pallets a day,
      and a depot in all five that it had left, while another depot and a plant stood there before they
      opened. With the plan, its stock point in Okinawa was no plant, and the tooltip of a road that it
      widens had the capacity of today. The report has today's network and the change sets of all quarters
      and of the projects in the plan, each with all that it takes to follow it in either direction, and
      the page follows them to the network of a view. A test does so between the versions themselves.
      Pointing at a project shows it on the whole plan, and then the round on the clock comes back. The box
      of a lane says that its figures are today's. Damage is drawn over what the plan has built (406 of the
      2,000 events cut or slow a new lane, and it stayed green), and a sea route that is slowed or goes is
      dashed as in the legend. Rejected: a list of lanes and sites for each of these networks in the report
      (226 and 1,420, of which a few differ); the capacity histories of the lanes, which the report has as
      well (they know nothing of depots, plants and transit times).
92. **A call can be stopped anywhere, and nothing shows that it was (0.5, #411).** Ctrl+C had to wait for
    the end of a native call, and a server had no way to give one up. Hundreds of functions, most of which
    cannot fail, would have needed a parameter and an error path for it.
    - **The stack is unwound.** The loops of the library call `cancel::poll`. When the call has to stop, that
      unwinds with a private payload up to `cancel::run`, like the queries of rust-analyzer. So no
      signature changes, a function that cannot fail still cannot, and a partial result has no way out.
      There is no panic message, and a `catch_unwind` in between only delays the end until the next poll.
    - **A poll has to cost next to nothing.** A thread-local variable is slow to reach on some platforms
      (25 ns on Windows with GNU tools), so a counter of the whole process says whether any call runs under
      a token, and a loop counts its polls in a variable of its own. A look at the token comes after up to
      1,024 of them, and sooner when the last ones were more than 4 ms apart: steps can become a thousand
      times longer within one computation. The counting makes the library 2 to 3 % slower; two innermost
      loops that polled through the thread-local variable were 8 and 10 % slower.
    - **What was collected is released elsewhere.** A query that has made a hundred million rows needs
      a second and more to release them, which counts for whoever waits for its end. The unwinding hands
      the large collections to a thread of their own. (In the usual case the call releases them itself, so
      that its memory is free when it returns.)
    - **Whatever is half-written is thrown away or finished.** `Graph::transaction` restores the
      workspace and takes back its new IDs in a destructor, not only for errors. Batches are made
      on a draft or run without looking at the token. What a version computes once and keeps is a cell
      that the next one fills if the first one was stopped. Nobody polls with a lock in hand: the
      question to the program around may need the interpreter, which another thread can hold while it
      waits for that lock. Tests stop a statement, an index update, a pull and other operations at every
      single poll, one after the other, and compare what is left with an operation that was not
      stopped.
    - **Edits and commits finish, and statements are undone.** An edit has nothing to compute that is
      worth giving up, so it only looks before it begins, which ends a loop of edits. (Importers are
      stopped in the middle of a batch: nobody else has the workspace that they fill.) A statement can
      compute for hours, and has the transaction that errors need anyway. Operations of a repository can
      wait for a slow server or a lock, so they stop as well, but only between files: whatever a broken
      connection can leave behind is allowed, and nothing else.
    - **Python looks for signals itself.** The main thread attaches to the interpreter every 50 ms of a
      computation and lets it run the handlers. What they raise stops the call and is raised by it. No
      thread watches from outside, and calls in other threads never attach.
    - **A block belongs to a context, and ends for everybody.** The innermost `cancellation` is in a
      context variable, so asyncio tasks do not get in each other's way and `asyncio.to_thread` just
      works. A task can outlive the block that it was started in and keeps its context, but a block that
      has been left does not count any more. Neither does its time: nobody waits for that result.
    - **The workspace of a Python `Graph` moves to the call that uses it.** The lock is held for moments
      only, so a second thread can be interrupted while it waits, and a signal handler that needs the same
      graph gets an error instead of waiting for itself.
    - **The effect of a call comes last (fourth review of 0.5, #613–#622).** The first version was right
      about the core and wrong at its edges, where Python objects are read and made. A statement had
      changed its graph before its rows became objects, a transaction had committed its graph before the
      version was published, and an importer had emptied an iterator before it looked at the token. So
      whatever can be stopped comes first now, and the change is one last step. For the same reason a
      writer looks at its token once more when it has the lock that it was waiting for, and a garbage
      collection forgets a commit when it deletes it, not at the end.
    - **The arguments of an edit belong to the edit.** Reading them looks for Ctrl+C, which ends an
      iterator without an end, but not for tokens. Otherwise the 17th item decided whether an edit was
      refused.
    - **An edit asks once, and for certain (#651).** Loops look at the token at every n-th step, and an
      edit has no steps. So a closure in Rust that makes one edit after the other could make some more
      after it was cancelled. An edit and a commit read the clock now before they begin, unless they are
      a part of something that polls itself.
    - **Short lookups just answer (#652).** To ask whether to stop costs a microsecond, more than the
      neighbors of most nodes. So lookups ask only if they find more than 10,000 items.
    - **A block refers to the block whose token it was given.** A copy of the list was twice as long at
      every level, and it kept the time limits of blocks that had been left since.
    - **Code of the program is called in one place,** which also converts and releases what it returns:
      both can run more of that code, and none of it may be unwound.
    - Rejected: a `cancel` parameter for every function; a result with what was computed so far (an
      approximation has functions of its own, with stated errors); a helper process for each call (it would
      copy the graph); a deadline in the options of single functions (Datalog, SPARQL and others have limits
      of work instead, which do not depend on the speed of the machine); `extern "C-unwind"` handlers that
      leave a call from inside of a signal.
93. **Every index says what changed (issues #449, #452, #460).** `Paths.diff` and
    `StandingQuery.changes` compared two versions of an index in time that follows the change. The other
    indexes made their callers read two whole results.
    - **The same two shapes everywhere.** An index with an answer per node (or edge) has `diff`: `{node:
      (old, new)}` for the nodes of both versions. One that holds sets has `changes`: what was added and
      removed. Both take any two versions of a lineage in any order, because the persistent structures
      of siblings share blocks as well as those of a version and its child, and both refuse indexes
      that answer different questions (`IndexMismatchError`).
    - **A component is named by its smallest ID.** Component indexes have no answer per node of their
      own, so `diff` needed a name for a component that depends on the version alone. The root of the
      union-find keeps it in the field that held the root itself, without more memory. Rejected: the
      changed components as lists of nodes (one node that joins would list the largest component
      twice), and lists of children in the union-find, which would find the renamed nodes without
      reading a component but double the index.
    - **No `diff` for PageRank.** Its scores are approximations, and every update moves nearly all of
      them by less than the error bound; the difference would say nothing.
    - **Feeds come from the trees, not from a log.** Datalog, SHACL and the reasoner compare the
      persistent trees of their two versions and skip the nodes that both have. A standing query
      records the rows of its last update instead, which costs memory in every version and knows only
      the step from a version to its child. Datalog numbers values per version, and a number whose value
      is gone goes to the next new value, so facts compare by value and not by number.
    - **The questions are compared, not the objects.** Two validators have the same shapes when their
      compiled shapes are equal, not only when they share one `Shapes`: a process that loads the shapes
      again can compare with a validator that it made before.
    - **A validator reads a reasoner's relation, not a materialized snapshot.** `materialize` makes a
      child on a side branch, so a validator of the closures could not follow the versions (decision
      72). The entailed triples have the column orders that validation needs, because the rules for
      subclasses join in them, so a second way to read triples was all that validation needed; the
      difference of the relation is the change that starts an update. Class membership is one lookup
      there: the closure has the types of the superclasses. So a change of the class hierarchy is a set
      of changed types, and the rebuild that asserted triples need after it falls away. Rejected: a
      snapshot of the closure per version in a lineage of its own (it writes the entailments twice and
      needs the same difference to be made), and class membership through the reasoner's class-level
      relations (they answer for classes, not for paths).
94. **Tables and rdflib graphs are read as they are (#444).** A data frame had to become a list of
    tuples, and an rdflib graph a document, before there was a snapshot. Both detours cost more than the
    import, and nothing led from a snapshot to a table.
    - **PyArrow takes the columns apart, the native module copies their memory.** All libraries of data
      frames offer the Arrow C stream interface, but reading its structs takes `unsafe` code, which the
      bindings do not have. PyArrow has it. `chronograph._arrow` passes the part of each buffer that the
      rows use through the buffer protocol, and the way back wraps buffers that the native module has
      filled. PyArrow is optional and imported by these functions only, like NetworkX. Rejected: an
      Arrow crate (a large dependency in everybody's wheel), reading the C structs here, and
      `to_pylist()` (an object per cell, the cost that this avoids).
    - **What has no exact attribute is refused, before a row is read.** A date, a decimal or a float as a
      weight would come back as something else. The error names the column and its type, and a cast
      in the data frame says what is meant. Rejected: converting what looks similar (units, time
      zones and rounding would be guesses).
    - **A null means that there is no value.** The attribute is not set, and a field of a struct is left
      out. Rejected: `None` for the fields of structs, as PyArrow reads them. Tables fill up the fields
      that any row has, so what one row holds would depend on all the others.
    - **`to_arrow` converts nothing.** A column has the one type that holds its values exactly, or there is
      an error with the attribute and the place, so the tables always lead back to the same content.
      Rejected: floats or JSON text for mixed columns (another graph comes back, and nobody said so) and
      union types (data frames do not read them).
    - **The first bad row, whatever the batches.** A batch is tried as a whole, and only a refused one
      is searched for its first bad row, by halving. Rejected: checking every row by itself before
      (all imports would pay for the few that fail), and errors without a row.
    - **`from_arrow` makes a root, like the other importers.** The next version of the same history is
      `apply_diff(diff_by_content(...))` on a branch, which the recipes show. Rejected: a function that
      updates a workspace from a table (two calls in one, with rules of its own for missing rows).
    - **The columns are `source`, `target`, `weight`, `key` and `id` unless told otherwise.** NetworkX's
      `from_pandas_edgelist` has the same names for the ends. Every other column is an attribute, so
      nothing is left out without a word. Rejected: `u` and `v`, as the issue proposed (tables rarely
      have such columns), and a list of the columns to import (a data frame selects them in one call).
    - **`parse` defines what `from_rdflib` means.** The terms are read directly, but the snapshot is that of
      the same RDF as text, with blank nodes labelled by their content. `to_rdflib` returns a `Graph` and
      raises an error where that would leave named graphs out. Rejected: always a `Dataset` (iterating
      over one yields quads, so code for graphs breaks), and a class that depends on the content.
    - **Attributes in batches.** Edges of a table bring several attributes each, which made the core look
      up the ends and the edge again for each of them. A batch is now ordered by edge with the radix sort
      that finds repeated edges, instead of a hash set and a map of lists, and every importer is
      faster. Rejected: a second path for tables only (two sets of rules for one result).
95. **SPARQL reaches inside triple terms, and stops when it has its answer (0.5, #450, #269, #544, #554).** The
    RDF 1.2 terms were there, in the data and in results. What was missing is the part of SPARQL 1.2 that
    asks for them. And the engine computed all solutions of a pattern for `LIMIT 10`, `ASK` and `EXISTS`.
    - **A hidden variable for every triple term.** `?r rdf:reifies <<( ?s ?p ?o )>>` is the triple pattern
      `?r rdf:reifies ?t` and a step that relates `?t` to its parts. The step takes a term apart or puts
      one together, whichever side is known, so the planner runs it as soon as one side is, and never
      before. The node ID of a triple term contains those of its parts, so neither direction needs an
      index. The parser writes reified triples and annotations out as triple patterns, and the rest of the
      engine knows one form only. Rejected: matching the parts while the triples are read (every kind of
      scan would need it, and paths and unions as well).
    - **A term is looked up before it is made.** Joining `?x :p ?y` with `?r rdf:reifies <<( ?x :p ?y )>>`
      makes a term for every `:p` triple, and most have no reifier. For the object of a triple pattern the
      nodes and the annotations tell whether the data has it, and the others are not kept. A term inside
      another one is always made: no triple needs to have it.
    - **The working draft, but not where it changes SPARQL 1.1.** The drafts of 22 December 2026 are the
      specification of everything new. Where they give an old query another answer (conditions that are
      strings with a language or ill-typed literals, and the definition of `EXISTS`), the Recommendation
      decides: working queries would fail otherwise, and a draft can change again. The harness of the W3C
      suite pins the one test that this concerns.
    - **Texts of SPARQL 1.1 keep their meaning.** `<<` is a new token, but `?x <<http://ex/f>(1)` is a
      comparison. Where an operator can stand, the tokenizer reads `<` and the start of an IRI.
    - **No term that nothing can hold.** RDF documents nest triple terms 64 levels deep. A template or an
      expression that makes a deeper one ends the query with a `LimitExceededError`. An error of the
      expression alone would leave a variable unbound and hide it.
    - **Deleting needs a name.** `DELETE { ?s ?p ?o {| :source ?x |} }` stands for a reifier that is a new
      blank node, which matches nothing. The grammar forbids it, and the message says what to write
      instead.
    - **Oracles.** The W3C suite of the draft, a search that tries every triple for every pattern, and
      rdflib on a copy of the data in which each triple term is an IRI described with RDF 1.1. The search
      found a mistake that the suite does not: a triple term inside another one had to be the object of a
      triple as well.
    - **Operators are cursors (#269).** Each one gives its next solutions when the one above asks, and no
      more than it asks for, so whoever stops asking stops everything below. A step that goes through its
      input in order, and gives what one solution leads to before what the next one leads to, gives the
      same list as the step that reads and writes whole tables, so the order of solutions, which decision 70
      promises, is what it was. Digests of 2,000 ordered results that the former evaluator computed are part
      of the tests. A basic graph pattern is matched depth first in one row that its atoms fill and clear,
      where every atom wrote a table of rows before. Most complete evaluations became faster by that
      ([measurements](performance.md#sparql-05)).
    - **As many at a time as are asked for.** One call per solution through every operator made complete
      evaluations slower. A filter, a projection and `DISTINCT` ask below for as many solutions as they
      still have to give, because one solution there makes one here at most, and a step of a group asks for
      one. The number of quads that a query reads is therefore the same as with one call per solution, and
      tests pin it for 28 queries.
    - **Paths and parallel edges as well (#544, #554).** The operators of a path gave their ends as whole
      lists, so `LIMIT 1` of `:a (:p+)? ?x` followed the closure, and the first of the parallel edges between
      two nodes came after a look at all of them. A later edge that is no triple made such a query fail.
      Every operator of a path is a cursor now, and making one reads nothing. A sequence follows a node as
      soon as its step before has come to it, and each node once, which gives the order of the lists. If both
      ends are given, the last step looks for the triples between its two nodes only. Parallel edges are read
      up to 32 at a time, then up to 256. An edge that is no triple ends such a group, and is an error when
      somebody asks for the next one. The test is a model that hands over edge by edge until it is told to
      stop, so it knows which edges an answer needs. Rejected: one parallel edge at a time, because finding
      the place again costs more than reading some edges ahead.
    - **Joins decide from the first left solution.** Whether a pattern is matched for each left solution
      or once depends on whether the first one binds a variable of it, as before. The right side of other
      joins is read as the first left solution goes through it, then kept with an index over the variables
      that every left solution has bound so far. A left solution that lacks one of them makes the index
      anew without it, which can happen once per variable. The former index was over the variables that
      all left solutions bind, but that takes all of them to know. (Decision 103 has another index.)
    - **Functions with a state see the order of the tables.** `RAND`, `UUID`, `STRUUID` and `BNODE` give
      values by the order of the calls. An operator that holds one still reads everything before it goes on.
      Rejected: calling them as solutions come, which would change the results of queries that have nothing
      to stop for.
    - **An error is one of what is read.** Data that is no RDF and `max_solutions` count where the
      evaluation gets. An unsupported `SERVICE` is an error from the start: whether the evaluation gets to it
      would depend on the data.
    - Rejected: passing the number of wanted solutions down to operators that still make tables (it helps
      a single pattern, but not a join or a filter, where nobody knows how many inputs one answer takes);
      blocks of a fixed size (they read more than the answer needs, and an `EXISTS` runs once for each
      solution); keeping the best `n` for `ORDER BY ... LIMIT n` (everything is read all the same).
96. **Exact programs at the speed of floating point, solved again from a basis (#459, #269).** Decision
    67 left a plain simplex behind, which took minutes for a concurrent flow on a 30 × 30 grid, and a
    solver that knew nothing of the program before.
    - **A basis is a hint without numbers (#459).** It holds one state per variable and constraint, so
      it fits a program with other costs, bounds and right-hand sides, can be stored and compared, and
      cannot make an answer wrong: the certificate is checked against the program at hand. One that
      is smaller than the program is taken for an earlier state of it, one that is larger is refused,
      and whatever else does not fit is repaired. Rejected: tying a basis to its program by an ID (a
      program built anew, or read back in another process, would have none that fits); a solver object
      that keeps its factorization (state between calls that nobody sees, for a part of the time that
      is small by now); coefficients that change (the basis would say little about the new program, and
      copies could not share them).
    - **Programs as handles in WebAssembly.** `lp_create`, `lp_update` and `lp_solve` keep a program in
      the session like a snapshot, because sending it with every scenario costs more than solving it.
      `linear_program` takes and returns a basis as well, for callers that do not want to keep state.
    - **Two simplex methods.** After a change of right-hand sides or bounds the last basis is dual
      feasible, after a change of costs or with new columns primal feasible, so each case has its
      method, and any basis is served by the dual method followed by the primal one. Steepest-edge
      prices, the long-step ratio test and changed costs give the dual method as many pivots as HiGHS
      takes; the exact dual method takes the largest infeasibility, because it only corrects. Rejected:
      the composite phase 1 of decision 67 (it treats a slightly infeasible basis like any other);
      partial pricing (a scan of the prices is cheap next to a pivot, and a worse choice costs pivots);
      steepest edge in the primal method (its weights cost one more solve per pivot than those of devex,
      with which it takes as many pivots as that of HiGHS).
    - **Lifting instead of a rational factorization.** The numbers in a rational LU are determinants. On
      a 50 × 50 grid it took 100 s where the solution, found by p-adic lifting, takes 0.2 s. The digits
      are taken for the solution only when a bound on both sides of the system makes that certain, so
      there is no probability in it. The integers have any length; words are the fast case. Rejected: a
      check of the lifted solution by multiplication (the bound costs nothing); several primes and the
      Chinese remainder theorem (a factorization for every word of the result instead of one).
    - **The certificate is checked as before**, from the definitions and against the program as it was
      given, but with every vector over one denominator, so that the sums are sums of integers. Sums of
      fractions take a gcd for every term, which was more than half of the time of a solve from a good
      basis.
    - **Refinement before exact pivots.** What the tolerances of floating point hide is found by looking
      again from the exact solution, with the errors magnified, which takes a few more pivots in
      floating point. The exact simplex stays for what that cannot settle, for `float_guidance=False`,
      and as the method that terminates on every input.
    - **First paths from prices, not from the master problem.** Column generation spent its rounds on
      finding prices. A few passes of the multiplicative-weights method find nearly the right ones
      without a linear program, and the paths on the way: 3 rounds instead of 136 for the largest
      concurrent flow of 100 commodities. It is the approximation scheme that decision 67 rejected as an
      answer, used as a start. Of equally short paths the one with the fewest edges is taken: a master
      problem without many prices makes every detour a shortest path, and columns that take one get in
      each other's way (17 s instead of 0.9 s on a 20 × 20 grid before the passes existed). Rejected:
      smoothing the prices between rounds (no gain after the passes); passes from the duals in every
      round (fewer rounds, but larger master problems and nearly as many pivots); stopping the master
      problem early to price more often (more columns than it saves pivots).
    - **Phase 1 only where it is needed.** Minimum costs start with a price on what is not routed, which
      looks for room and for cheap paths at the same time, where phase 1 looked for room alone and
      phase 2 then left most of its paths again. Floating point can take a demand for routed that is
      not, and the price can be too low for a path that is the only one, so phase 1 remains for what
      this start does not settle, and for the proof that demands cannot be routed.
    - **Costs.** No presolve, and two methods, a prime field and a refinement to maintain. What is left
      of the time of a solve from a good basis is the exact part and the certificate, a few microseconds
      per variable. Several solutions can be optimal, and the engine returns other ones of them than
      before.
97. **A repository keeps both sides of a merge (issues #461, #269).** What a merge had merged was
    known in memory only (decision 73). After a reload, and on every other machine, `revert` refused
    the commits that had come in with it, and those commits were not even stored.
    - **The record is a part of the commit.** The object of a merge holds the ID of the merged
      version beside that of its parent. So the commit ID covers both histories, a record cannot be
      lost, added or exchanged unnoticed, and equal merges have equal IDs everywhere.
    - **Only merges change.** Their objects have a format of their own, which programs that know
      only the first one refuse instead of misreading. Every other object keeps its bytes and its
      ID, and so do the merges that 0.4 stored: ordinary commits, whose merged side nobody knows any
      more. The marker of the repository stays, too, so 0.4 can work on a repository without new
      merges.
    - **A history is everything that both links lead to**, for all that a repository does. `store`
      writes it, also a merged side that nobody had stored; `log`, `is_ancestor`, collections,
      clones and pushes go by it. A stored commit still implies its whole history, without a third
      state between present and missing. In memory a version keeps one parent. Indexes, `as_of`,
      diffs and merge bases (changed by 101) follow the parents, so a merge changes no result there.
    - **A fast-forward loses nothing**, and that is all it means. A ref can move to every commit
      whose history holds its own, whichever side of a merge it is on. `publish` in turn replays
      only what the tip does not hold on either side.
    - **One version per commit in a handle.** The same change made twice on one version gives one
      commit and two versions, and a history can hold both. A handle remembers a version only if
      everything it contains loads as the version that it contains. Otherwise the common ancestor of
      two loaded versions, and so the result of their merge, would depend on what the handle had
      seen before. The model test found that, in about one of a hundred random histories.
    - **A shorter history drops the branches that began before its root.** `compact_ref` makes
      younger ones again, with their merges. A link to an older one would keep the whole old history
      alive, which is what the operation is there to end. For the same reason a version made by
      `without_history` has no record, also when it takes over the content of a merge.
    - **A page of a listing goes on from several commits at once**, the nearest first. After a merge
      a history has several open ends, and one request for each would mean one request per merge. In
      simulated histories of about 200,000 commits this took 56 pages for a single line, up to 78
      with feature branches, two lines that keep merging each other or 200 parallel lines, 184 with
      5,000 parallel lines, and 2,550 where 50,000 branches were still open at the end. The server
      keeps nothing between requests, so pages can overlap; a client bounds how much.
    - **Clients say which objects they read**, and a server lists the parents alone to those that do
      not say it. Without merges, old and new programs understand each other in both directions; the
      object of a merge ends the exchange with an error about its format.
    - Rejected: a record beside the object, in a file or a ref of its own (the IDs of merges would
      have stayed, but two repositories could disagree about the same commit, and every transfer and
      collection would have to treat a second kind of data); storing the ID of the merged version
      without its commits (a revert would fail exactly where it is needed, on another machine); a
      new format of the whole repository (it locks out 0.4 where nothing has changed for it); two
      parents in memory (decision 73).
98. **The query language looks nodes up in indexes that follow the versions, and standing queries
    maintain every clause that reads (0.5, #269, #688).** A statement tried every node for a pattern like
    `(n {mail: $mail})`, `MERGE` for every row, and built the dense adjacency of its workspace before it
    read anything. A standing query with `OPTIONAL MATCH`, `UNWIND`, `WITH`, `UNION` or a relationship of
    variable length was evaluated from scratch on every version.
    - **The indexes come about by themselves.** The first statement that can use an index of the labels
      or of an attribute builds it; writes, commits and branches keep it, and a version without it takes
      the one of an ancestor and the changes since. There is no `CREATE INDEX`: a user would have to know
      which one a statement needs, and versions would differ in something that is not content.
    - **An index is a persistent B+ tree of `(value, node)`**, in the order of `ORDER BY` and then of
      IDs, so equal values, ranges and prefixes are runs of entries whose length is known before one is
      read. It is the tree in which standing queries keep their rows.
    - **It moves forward only**, to descendants of the version it was built on: its inner nodes may name
      nodes that are gone, and only the history of a version that used a handle is sure to keep its ID.
    - **A lookup gives candidates, and the matcher checks them as before.** So it may give too many
      (`1` and `1.0`, a list with a null in it), and it must not leave out a node on which an earlier
      check would raise an error: conditions after one that can fail are not looked up. Random statements
      full of such errors compare the lookups with trying every node, in rows, order and errors.
    - **`IN` looks into a set (#688).** It went through its list for every row, which takes the product of
      the nodes and the items for `WHERE id(n) IN $ids`. A list without variables of the row is the same
      for every row, and holds no node. So its set is made once for the run of a statement, when a row
      first needs it, and kept for all versions of a standing query. The equality of the set is `=`, and a
      miss is null where a comparison is: going through the list stays the definition, and the tests
      compare the two. Rejected: a set in the plan (it depends on the parameters), and comparing lists by
      their items to find out that a row has the same one as the row before (that takes as long as `IN`).
    - **Rows share their lists and maps.** `WITH $ids AS ids MATCH (n) ...` had a copy of the list in every
      row: 99 MB for 2,000 rows with 2,000 IDs each, and a hundred times that for ten times as many of
      both. The evaluator's lists and maps are counted references now, which are copied only where one is
      changed. That two rows have the same list is then seen by its address, so the second one makes the
      set for all that follow. Deleting an element puts null in its place in every row; the rows that
      shared a list before share the new one.
    - **The nodes of a list are looked up only if that pays**: if four times its items are at most the nodes
      that are left to try. To find a node by its ID or value and to sort what was found takes longer than
      to ask a node whether it is in the set. The factor is an estimate, and a wrong one costs little: in
      both ways the time grows with the sum of the two sizes, not with their product.
    - **The graph is read as it is until that costs more.** Reading an adjacency list from the persistent
      state takes several times as long as from the dense adjacency, which takes a pass over the graph to
      build. A statement counts the lists that it reads and starts over on the dense adjacency once they
      would have paid for it, so no statement costs much more than twice the better way.
    - **A standing query is a chain of stages**, cut where the query itself needs all rows (`ORDER BY`,
      `DISTINCT`, aggregates, pages). Between two cuts, delta queries seeded at the changed elements find
      the matches as before (decision 71); at a cut, the rows that a stage lost and gained are the change
      of the next one. A plain `WITH` cuts nothing, so its rows are not kept.
    - **A row that an update touched goes through the later stages as a whole**, even if it is equal to
      what it was, unless it holds no changed element and has not moved. So the rows left alone hold
      unchanged elements only, and one rule decides who finds a match: the first change on its way.
    - **The row of nulls of an `OPTIONAL MATCH` is a match like any other**, which is the same in both
      versions only if the clause has no match in either. The prefixes after which it matched something
      that changed are noted; only for them the two versions can differ.
    - **A trail binds its nodes in between only if a variable holds it**, since the query cannot read
      them otherwise. An attribute that changes on a hub then leaves the trails through it alone.
    - **Pattern predicates and `EXISTS` stay recomputed.** Their value depends on the absence of matches
      anywhere in a condition; `OPTIONAL MATCH` with `IS NULL` expresses the common case. (Until decision 137.)
    - Rejected: an index for every attribute from the start (most are never asked for, and each costs
      about as much memory as the values); an estimate of the cost from statistics instead of starting
      over (it is wrong for the statements that matter, and the length of a run is already exact); a
      dataflow of operators that each keep all of their rows, as DBSP does (joins of single
      relationships keep far more than a query returns, and lose the order and the errors of `query`).
99. **The reasoner compares literals by value, constraints may be queries, and shapes may be recursive
    where no negation is on the cycle (0.5, #269).** Two items of the list of missing features: the
    datatype rules of OWL 2 RL (table 8), and what SHACL has beyond its core.
    - **Identity, not equality.** "The same value" is what OWL 2 defines: `xsd:decimal`, `xsd:float` and
      `xsd:double` are disjoint, `0.0` and `-0.0` differ, and so do times that name one instant in two
      time zones. `=` of SPARQL and the comparisons of SHACL say otherwise, and stay as they are. With
      them `dt-eq` would derive `owl:sameAs` between things that OWL 2 calls different.
    - **What a reader can see is derived.** To the letter every literal has a type for each of a dozen
      datatypes, and each pair of literals with different values is a triple. Those triples have literals
      as subjects, so they are no RDF and no result has them. The program derives the types only for
      datatypes about which the graph says something, and compares two values where the graph says that
      they are the same. A test runs the rules to the letter next to ours. Rejected: the letter
      (quadratic in the literals), and rewriting literals to a canonical form when they are read (an
      explanation could not name the literal of the document). When two different literals become the
      same, the letter reports each datatype that one of them has through the other. We report the pair.
      Which literals differ is also seen by axioms that use `owl:differentFrom` like any other property:
      a chain through it ends in triples that are RDF, and they were missing (#545). So the pairs are
      derived when an axiom gives this property to a rule that reads any property. Four kinds of axioms
      do not need them, and may stand in any ontology (the one of OWL itself has the first two): a domain
      and a range concern every literal, since each differs from some other, and for irreflexivity and
      disjointness with `owl:sameAs` the values are compared. Rejected: deriving the pairs whenever the
      graph mentions the property (a label would cost the square of the literals), and only those that a
      chain meets (what it derives is quadratic all the same).
    - **Datatypes that `rdf::xsd` does not know** are left alone: no value, no type, no inconsistency.
      Rejected: taking their lexical forms as values, which would make `"0a"` and `"0A"` of
      `xsd:hexBinary` different. The one exception is `rdf:PlainLiteral` (#608): its values are those of
      the literals with and without a language tag, which the reasoner knows. For `chronograph.rdf`,
      SPARQL and SHACL it is a datatype like any other that they do not know.
    - **Values of variables without a rewritten query.** SHACL-SPARQL defines pre-binding by inserting a
      table of values into each group, which means a new plan for every focus node. The engine already
      evaluates `EXISTS` with the values of the solution around it, and that gives the same answers with
      one plan for a version. The exception is a path of length zero from a term that is not in the
      graph; there the table is inserted. Random queries are evaluated in both ways. Rejected: joining the
      solutions for all nodes at once (the subqueries and aggregates of real shapes are per node).
    - **A path asks for a node where two variables meet, also hidden ones (#551).** A term matches itself
      along an empty path, and a variable only the nodes of the graph. A sequence is a join over variables
      that nobody has written, so `$this :p?/:q? :a` asks whether `:a` is in the graph although a constant
      is at its end, and `:a :p?/:q?/:r? :a` does so without any variable. Where a path asks, the table is
      inserted for a value that the graph does not have, and every triple with this term is one that the
      query reads, whatever its predicate. Looking at the two written ends had missed both.
    - **What a query may depend on is found by an analysis, not recorded.** Every triple pattern that is
      connected to a variable with a value becomes a path of the access automaton of decision 69, so the
      backward search finds the focus nodes for a changed triple. A pattern without a connection concerns
      every focus node. `OPTIONAL` may rely only on what comes before it, since a value that later
      patterns reject can still take the place of an unbound one. Rejected: validating all focus nodes
      after any change that a query can read (a price would concern every order), and recording the reads
      of each evaluation (memory for everything read, as in decision 69).
    - **An error of a query is an answer, but not one that the analysis can follow (#550).** It tells which
      triples can matter for the solutions. A plan reads more: each branch of a `UNION` on its own, and what
      comes first by the numbers of neighbors. So one edge that is no triple, or one term at the limit of
      nesting, made new validations fail on versions that an update had accepted. Errors have no other
      sources, and data on which a query can fail are rare: so their number is counted, it follows the
      changes, and while it is not zero every version is validated from scratch, with the reason. The first
      update pays for a pass over the edges of the old version. Rejected: following what plans read (each
      choice of the planner would have to be repeated in the analysis), evaluating sub-plans without errors
      and raising them only for solutions that join (`BIND` and filters would have to carry them), and the
      pass when a validator is built (most are never moved).
    - **The answer depends on the solutions alone.** The order in which the engine finds solutions follows
      from sizes that also change with triples that no pattern matches. A `LIMIT` or a `SAMPLE` would then
      change without a reason that the analysis could see. So ties are broken by the terms, and
      aggregates that depend on the order get sorted solutions. `NOW`, `RAND`, `UUID`, `STRUUID` and
      `BNODE` are errors for the same reason. The order of terms is that of `ORDER BY`, for which a time
      as `xsd:dateTime` and as `xsd:dateTimeStamp` is one, also inside a triple term. The plan still
      chose between these two (#560), so in the queries of shapes the node IDs decide in the end, for
      `MIN` and `MAX` as well. Rejected: doing so in all queries, whose `ORDER BY` promises to be stable.
    - **A failure is no violation (#556).** A check for `sh:not` or `sh:node` ended with the first result,
      and which one that is followed from the labels of blank nodes. So the same shapes passed a node or
      signalled the `?failure` of a query. Any query can fail, by its `?failure` or by an edge that is no
      triple, and which shapes lead to one is known when they are compiled. Checks of these shapes run to
      the end. The others still end with the first result, and constraints come in the order of the stable
      labels of decision 64, so that labels decide about nothing, not even which edges are read. Rejected:
      running every check to the end (the alternatives of `sh:or` and `sh:xone` fail most of the time).
    - **Mistakes are found when the shapes are compiled.** All that the Recommendation forbids in a query
      is an error then, with the name of the shape, used or not, and so is a parameter whose value its
      declaration does not allow. pyshacl looks for most of it with regular expressions, when a constraint
      runs. `$shapesGraph` and `$currentShape` are optional in the Recommendation and not supported: the
      shapes graph is compiled and gone. Queries see the data graph only, without named graphs.
    - **Recursion: the greatest solution, without negation.** SHACL leaves recursive shapes undefined.
      Without a negative reference on the cycle there is a largest set of conforming nodes, which is also
      what the supported models of Corman, Reutter and Savković (2018) allow for a target, and what ShEx
      defines: a node fails for a reason that can be shown. Negation between cycles is fine, as in
      stratified Datalog. Rejected: the least solution (friends who know each other would fail, for no
      reason that a report can name), the stable or three-valued models for cycles with negation (some
      nodes would conform and not, or neither, which a report cannot say), and refusing all recursion
      (shapes for lists, trees and networks are recursive by nature, and most of them negate nothing).
      The refusal that is left names the parameter and the way around the cycle.
    - **Recursion is solved with a queue.** All pairs of shape and node on a cycle are assumed to conform,
      a pair that fails sends those that relied on it back, and pairs that were read last go first, so a
      node with many values waits for all of them. Ways may be long without a deep stack. In the automaton
      a cycle of shapes is a cycle, which paths with `*` had already.
    - **Oracles.** owlrl knows neither the values of literals nor `"0"^^xsd:double` as a valid literal, so
      a model of the value spaces in Python gives it the triples of table 8, and it derives the rest.
      pyshacl reports equal solutions of a query once and stops a recursion after a few rounds, so
      results are compared as sets there, and recursion with a model of its definition. Of the W3C's 23
      tests of SHACL-SPARQL 22 pass; the other one needs `$shapesGraph` and must fail.
100. **A version is written in one pass, and an update gives up when its losses will cost more than an
     evaluation (0.5, #269).** Both were a way of working that is right for one edit and wrong for very many.
     - **Content is sorted, then written once.** A document, a snapshot file and an import of a multigraph
       became a version through the calls that edit one: a lookup for each end of an edge, a sorted insert
       into its bucket, an attribute map of its own. `bulk.rs` takes the content in the order of the IDs and
       writes tries, buckets and attributes from the leaves up. The handles and the structure are those that
       the edits would have made, so digests, files, diffs and sharing are what they were; a randomized
       test compares the two in handles, commit IDs, files, change sets and in what later versions share.
       Rejected: faster edits (the lookups and sorts for every edge are what costs), a second storage for
       loaded versions (every reader would have to know both), and a file that is mapped into memory (a new
       version of the format, to save half a second for a million triples).
     - **Equal attribute maps are one allocation where that shows without a search.** The edges of an RDF
       graph differ in the predicate only, those of a multigraph in key and weight, and the equal maps of a
       file mostly follow each other. That was four fifths of the memory. Rejected: a table of all maps of
       the lineage (a hash of every map at every edit, and entries to free).
     - **A document for a workspace that has content is compared in one walk along both**, in the order of
       the IDs, where hash maps of strings were built from both.
     - **What an update derives anew is no reason to stop.** An update of a Datalog index had half the work
       of the last full evaluation as its budget, whatever it spent it on (decision 65). A full evaluation
       derives what is new as well, so the budget rebuilt after insertions that an update would have
       followed faster: 43 of the 86 updates of twenty programs that it stopped although they were the
       better way did nothing but insert. The estimate stops 8 updates that would have been the better
       way, and none of them only inserts.
     - **What an update reads in vain has a bound.** Its search starts with the changed facts, in plans that
       a full evaluation does not have. Over twenty programs it took up to 1.8 times the work of a full
       evaluation for a derivation. But the datatype rules of decision 99 had a clause with a part that
       is not connected to the rest, and there every new literal was joined with every `owl:sameAs`:
       787,671 units instead of 18,057 for a batch of case reports. That clause got a relation for the
       connected part (`denotes`), and the search of any program ends when it has read as much as a full
       evaluation without a result. No update of the comparison comes to that. Rejected: a budget for all
       work again, and an estimate from the first changes, which may be the unusual ones.
     - **The bounds hold within one change (#555).** An update looked at them after each changed fact. One
       new arc at a hub with 1,024 arcs of each of two kinds was joined with every pair of them first: a
       million units, where a full evaluation takes 8,205. Now the counters hold what an update may still
       do, and the innermost loop compares the work with the point up to which there is nothing to decide,
       where it compared it with `max_work` before. That costs nothing that can be measured. It also covers
       what nobody had looked at: the search for another derivation of a fact in doubt, deriving deleted
       facts again, the rounds of a recursive relation, and the groups of an aggregate that are counted
       again, each of which a single fact could make just as long. The losses keep their estimates between two
       changes and may take a sixteenth of a full evaluation more within one, so that all 1,290 updates of
       the comparison take the same way with the same work for the same reason. A few derivations do not
       tell what one takes, so none is granted more than eight times what the evaluation took for a fact.
       Rejected: a look at every 64th fact in doubt (47 updates that rebuild would do so with at most 0.4%
       less work, and the published figures would not hold to the unit any more), and a look at every n-th
       unit of work (it saves nothing, as the comparison was there).
     - **What it loses is estimated while it goes on**, from counters that the update keeps anyway: how many
       facts have lost a derivation and what the checked ones have cost, and, once a sixteenth of a full
       evaluation has been spent, how many others each checked one has put in doubt. The rest is compared
       with a full evaluation of the facts that stay, scaled from the last one to the size of the version.
       Over 602 updates, `at` took 1.12 times as long as the better of update and evaluation in the mean,
       and 1.47 times with the budget. It is not better everywhere: 257 of them became faster by more than
       a tenth, and 28 slower.
     - **An index learns from its growth what its facts cost.** A stream starts with a version without
       data, and a full evaluation of that says nothing about the facts that come. An update that only
       adds facts, to a program without negation and aggregates, makes the derivations that a full
       evaluation makes for them: over sixteen programs it did 0.6 to 1.8 times that work. So it counts as
       a continuation of the last evaluation, and what a validator needs for new focus nodes as one of the
       last validation. Rejected: to learn from every update (with aggregates and negation they did up to
       78 times that work, since every change computes a group again), and from every insertion (an arc
       that comes and goes would make evaluations look dearer each time; so only an index that has grown
       beyond what was evaluated learns).
     - **The rule was chosen on some graphs and is measured on others.** More than two hundred variants of
       it were simulated on the traces of a grid of ten programs, and there the choice looks better than it
       is. The first comparison on new graphs and on five new programs showed that: in a closure by pairs of
       paths, whose facts have a hundred derivations each, the deletion of ten arcs rebuilt although the
       update was up to five times as fast. The rule took the cost of a fact in a full evaluation for a
       measure of the cost of a check, and the first facts of a wave for a sample of all. Both were changed,
       and the figures in [performance](performance.md#when-an-update-gives-up-05) are of a second comparison,
       on new graphs again and on five more programs.
     - Rejected: clocks (the same versions would take different ways); the share of the snapshot facts that
       change (15% of the arcs of a DAG put 83% of its closure in doubt, while an index can lose most of its
       snapshot facts and hardly notice, if they are notes that no rule joins); a histogram of the ranks,
       which tells how long the chains above the current rank are (it saw long waves earlier, but stopped
       more updates that would have been faster, and ranks stop being lengths when an index follows many
       versions); another fixed share (deletions stop paying off below 5% of the facts for one program, and
       still do at a quarter of them for another).
     - **A validator has a budget for its search only.** It used to stop when validating the affected focus
       nodes had taken half the work of a full validation (decision 69), and validated all of them then.
       Finding them can cost more than it saves. Validating them cannot, as a full validation does that too.
101. **A merge starts from what both sides contain, and commits decide where that is not one version
     (issue #462).** `merge` started from the lowest common ancestor in the tree of parents (decision
     23), also when the two versions had been merged before. What `ours` had undone since came back
     without a word, and what one side alone had changed again was a conflict. The records that know
     better had been there since decision 73, and decision 97 made them last.
     - **The base** is the version that both sides contain, parents and merged versions included, and
       that contains every other such version. If nothing has been merged in between, that is the
       lowest common ancestor, at the same cost. The tree keeps its place: ancestry, paths, diffs,
       time travel and indexes follow the parents, and `common_ancestor` and
       `diff_since_common_ancestor` mean what they did. What a merge starts from and what it changes
       have names of their own: `merge_bases`, and `merge_changes`, which is the difference between
       `ours` and the merge.
     - **Several bases.** Branches that have merged each other, neither with the other one's merge,
       have several best common ancestors. Every element then has the base that a merge of these
       versions would give it. That is the idea of Git's recursive merge, element by element and
       without a virtual version. A conflict among the ancestors concerns the element that has it and
       nothing else, and it is gone when both sides have settled on one value.
     - **The commits tell who has changed an element, not the values.** Of two versions with
       different values, the one without a commit of its own that has changed the element is out of
       date if the other one has such a commit. Only where both have one, the values decide, by the
       three-way rule. With one base, that is the usual rule. The issue had proposed to call a side
       unchanged if it has the value of any of the bases. That loses an undoing: both sides contain a
       commit that changed a weight from 1 to 2, one side sets it back to 1, the other one sets it to
       3. The base without that commit has the weight 1, too, so the result would be 3 without a
       conflict. In 6,000 random histories, 33,292 elements differed in a merge with several bases.
       The proposal decided 980 of the 2,228 conflicts silently, and reported 8,428 others, in 7,434
       of which one side alone had changed the element. A recursion on the values alone differs in 12
       cases only. But it goes back through every round in which an element has changed, for two
       branches that merge each other every night through their whole history.
     - **`Conflict.base`** is the base of the element. If it has none, it is a value that neither
       side has, from as near as possible in the common history. A change set can state a conflict
       only like this, so `apply_diff(merge_changes(ours, theirs))` gives what the merge gives,
       conflicts included.
     - **Commits that are made again.** `rebase` leaves out what the new base has got through a
       merge, and `rebase`, `amend` and `publish` make a merge again as a merge. They replayed the
       changes of the merge commit, which brought back what the new base had undone, and was a
       conflict where the new base was a later version of the branch merged. What the original had of
       the merged version counts as known, because the commits before it are made again, too. And
       what the merged version has of those commits counts as known to it: their copies are no
       changes that it lacks, or it would lose what it has undone of them (#747).
       `compact_ref` keeps every content, so a merge whose base it drops keeps its changes.
     - **Work.** A merge visits the versions later than the base, and reads the commits that one side
       alone contains, latest first and only as far as it has to
       ([algorithms](algorithms.md#change-sets-and-merges)). It takes the same steps after 400 rounds
       as after 40: 8 where one branch merges the other, 11 where they do so in turn, 26 where they
       merge each other at the same time, and 90 where both merge a third one as well. A first
       version that compared values took 24,078 and 27,056 steps in the last two cases after 1,000
       rounds. 10,000 branches of one version, merged one after another, take 0.6 to 0.8 s instead of
       0.25 to 0.4 s, because their merges are followed now. A load, which makes the merges again,
       takes as long as before. The search for the base of one element ends after 100 pairs of
       versions, with an error that names the element: a pair that is left out could contradict the
       others, so there is no guess.
     - **Later is not what was made last.** The walk goes by a number that is greater than those of
       all versions contained. The number of a version would do in memory. But a program that loads
       `dev` and then `main` has all of `main` after every commit of `dev`, and each merge would walk
       through the whole of `main`, both a new one and each stored one that the load makes again. So
       a version has another number for this, which stays near those of its two links whatever is
       loaded first. It takes the room that the time of a version had wasted.
     - **What it rests on.** A merge has no change of its own if it is what `merge` makes of its two
       versions. A version knows whether it is, and a repository finds it out by making the merge
       again. A merge that something else has written to a repository counts as a commit that can
       have changed everything: its content stays, and later merges compare the values.
     - Rejected: one of several bases, or the lowest common ancestor instead of them (the result
       would depend on the order of the commits, or bring back what was undone); a virtual base
       version (a graph with conflicts in it, at the cost of its size); two parents in memory
       (decision 73); a merge that leaves out what a side has undone only on request (nobody expects
       it to come back).
102. **`MERGE` creates only what it finds again, and the engine has no names of its own (0.5, #465,
     #473, #474, #477, #548).** A second review of the query language found a lookup that took a list with a
     node in it for a value without an order, a standing query that hid a column behind a name that it had
     made up, a `MERGE` that created the same node for every row, and a `DELETE` that refused a target
     for what the target leaves out.
     - **`MERGE` refuses a value that does not equal itself.** A pattern matches where a property equals its
       value, and null, NaN and every list or map that holds one of them equal nothing. The openCypher TCK
       wants an error for null (`MergeReadOwnWrites`); Neo4j has one for null and NaN, and cannot store a
       list with a null. Attributes can hold such lists and maps here, so the rule is the equality of the
       matcher and no list of values. A property that a pattern gives two different values falls under it,
       too. Rejected: an equality for `MERGE` alone in which null is null (it would find what a `MATCH` with
       the same map does not), and creating such an element once per statement (the next one would create
       it again).
     - **`MERGE` does not ask how nodes are connected.** All else that a property of the pattern can read,
       the properties, labels, types and weights of other elements, stays as it is when something is
       created, so the same row asks for the same again. A degree and the answer of a subquery do not:
       `{d: out_degree(a)}` asks for 0, creates the relationship, and asks for 1 from then on. A statement
       with such a property is refused when it is planned. Rejected: comparing the pattern with what each
       row created. Whether a statement is valid would depend on the data, and the comparison would miss
       what a later row or clause changes (of two nodes that each record the degree of the other, the
       second changes what the first asked for). Rejected, too: refusing every reference to an element
       that the pattern creates, as Neo4j does since Cypher 25. Its properties are harmless, and the degree
       of a node that was there before changes as well. The rule also refuses a degree that the creation at
       hand leaves alone, as in a pattern of one node: a `WITH` before the clause computes it. What
       `ON CREATE SET` changes is not checked: there the statement asks for the change.
     - **A range over lists looks at every list.** A comparison of two lists is decided by their first items
       that differ, and is null where these have no order, while the index, like `ORDER BY`, puts all values
       in one. So the lists below another one are no run of the index. That they are lists is all that is
       sure, and enough to leave out the other nodes.
     - **What the engine computes ahead belongs to an expression, not to a name.** Between backquotes a name
       can have any characters, so every name that the engine makes up can be one of the user's. Rejected:
       reserved names (a valid query would fail, or run slower, for what it calls a column).
     - **A check of the form refuses only what no row could do.** The TCK wants `DELETE 1 + 1` refused before
       the statement runs. What an expression takes of a list is another matter: only the row shows it. Each
       random target of the test is compared with the same expression behind a `WITH`, where the check
       cannot see it.
103. **SPARQL: data that is not RDF, results and limits (0.5, #468, #476, #478, #479, #481, #482,
     #484, #485, #533, #536, #547, #549, #552, #553, #693).** Two reviews found places where the engine did
     not keep its own rules.
     - **Whoever reads triples minds what fits, and nothing else (#476, #478).** A workspace can hold edges
       that are no triples. `SELECT ?s` failed at one, while `ASK`, `COUNT(*)` and `SELECT ?o` took it for a
       triple. Attributes that are no annotation made patterns fail that had nothing to do with them, also
       in other graphs. Now everybody asks for edges by graph, subject, predicate and object. An edge that
       fits and is no triple is an error for every form of query and update, whatever it returns, and for
       SHACL, the reasoner and `rdf.triples`. An edge that does not fit is not looked at. Attributes are the
       triples of a reifier here, whether they can be one or not, so a pattern that asks for their
       properties is told that they are none. The one exception is an answer that is there before: an `ASK`
       does not go on to look for errors.
     - **Rejected:** leaving such edges out without a word (a predicate with a typing error would make
       answers incomplete, and nobody would know), and checking the whole snapshot first (nobody could ask
       a workspace that holds other data beside its triples, and a `LIMIT 1` would cost a pass over all
       edges of every version).
     - **One function says which key a triple has (#547, #549).** `VALUES ?p { "cost" } ?s ?p ?o` found an edge
       whose key is the text `"cost"`: the index was asked for the node ID of the literal. The same pattern
       from a given subject found nothing. A union of graphs had the empty string as the name of the default
       graph, so the key `urn:q ` (with a space) was a triple of it there and nowhere else. A predicate and a
       graph have a key now, or none if the one is no IRI or the other no name, and every plan asks for it.
       Rejected: an error for such a predicate, because no edge fits, and the literal can come from the data.
     - **A path starts where its first step fits.** `?a :p+ ?b` went through all nodes of the graph, and so
       through all of its edges. It reads those of `:p` first. Only `:p*` and `:p?` need every node, for the
       paths of length zero.
     - **`EXISTS` makes a constant of a triple term (#552).** A path of length zero leads from a constant to
       itself, and from a variable only if the graph has the node. The hidden variable of a triple term
       (decision 95) stayed one although the solution at hand gave all of its parts a value, so
       `EXISTS { <<( :a :p ?o )>> :next? ?x }` was false where the pattern with the value written into it is
       true. `EXISTS` now puts the triple terms at the ends of paths together before it looks at its pattern,
       those inside others first. In other places it makes no difference, so they are left to the pattern.
       The pre-bound variables of a SHACL query are no such case: they get their values as if `VALUES` gave
       them, and a join makes no constants.
     - **Following a version fails where a new index does.** A validator or a reasoner that moves to a
       version with such an edge reads the same edges as a new one, or it is made anew.
     - **`RdfView` shows edges as they are.** It is the tool of the others, and of whoever wants to see such
       an edge; `RdfQuad::check` says what is wrong with it.
     - **Copies are counted by the blank nodes that are there (#468).** The copies of a structure have
       numbers, and an update must know which are taken. It asked for the first blank node of each copy. That
       one can be a reifier, which is folded into attributes and no node, so the update left a gap, and the
       labels were not those of loading the result. Any blank node of a copy tells now.
     - **A parameter has the name of a variable (#479).** The results show the names of parameters, and a
       line break in one made a header of two lines. The parser's rule for names decides now what a name is.
       Rejected: an escape in the header, because the format has none.
     - **Parameters keep their blank nodes (#553).** A new blank node gets a label that nothing uses. The
       engine asked the terms that it knew for that, and a triple term is one term: nobody saw the blank node
       in `<<( _:sparql1 :p :o )>>`, and `CONSTRUCT { [] :says ?t }` made another `_:sparql1`, unless
       something had taken the term apart before. The labels in parameters are taken from the start now, at
       any depth. The text of a query cannot name blank nodes, and queries of SHACL shapes cannot make any.
     - **Results have one writer (#533).** Python had writers of its own for every format. The one for XML
       searched the finished document for an attribute to see whether a literal has a base direction, and
       found it in the text of a literal. Python hands its table to the Rust writers now, which takes a
       quarter of the time. Anybody can make such a table, so `Solutions::new` checks it first.
     - **Joins look up the variables that both solutions bind (#481).** The right side had one index, over
       the variables that all of its solutions and all left ones bind. Where there is no such variable,
       `MINUS` compared every pair, even if the sides have nothing in common and nothing can be removed. The
       right solutions are in groups by the variables that they bind now. A left solution shares the same
       variables with all of a group. If there are none, `MINUS` skips the group. Otherwise an index over
       these finds the partners. What several groups give is merged by position, so the order of solutions
       stays. A group has eight indexes at most, because each takes about as much memory as its solutions;
       after that, one over a part of the variables finds candidates, which are compared as before.
       Rejected: an index over each variable alone. Two common values can be a rare pair.
     - **The constants of an `IN` are looked up (#693).** Every solution was compared with every item of the
       list: 4,000 triples and 2,000 numbers took 2.4 s. The constants that stand side by side are one set
       now, made when the query is compiled. One look says what a walk over them would: true, an error if none
       is equal and one cannot be compared, or false. `=` compares two numbers in the wider type of the two,
       so it is not transitive: an `xsd:float` can be equal to 16777216 and to 16777217. The set has each
       number in its own type and in every wider one. The errors follow from one fact each. A literal of an
       unknown datatype cannot be compared with any other literal, so it is enough to know that there is one.
       A time without a zone cannot be compared with one that has a zone if they are near, so the nearest one
       on each side tells. Variables and expressions between the constants are compared in their places,
       because an error that ends the query, and the values of `RAND()`, depend on how far a walk gets.
       Rejected: a join with the list, as for `VALUES`. It compares terms, so `1` would not find `1.0`, and
       the solutions would come in the order of the list.
     - **A match that waits keeps its groups only as long as there is room (#482).** `a.*z|a` finds every
       `a`, but a `z` at the end would void them all, so they wait with the positions of their groups. The
       limit of 16 MiB counted the threads of the matcher only. Now it counts these positions too. If they do
       not fit, the matcher goes on after the last certain match with the start and the end of each, and
       reads a match again for its groups when it is certain. It knows the end then: the first thread by
       priority that finds a match there is the right one, so nothing behind it is read, and all of this is
       at most three times the text. Rejected: an error (the pattern is harmless, and whether it fails would
       depend on the text), and always reading twice (few texts need it).
     - **An answer may nest deeper than a request (#484).** The WebAssembly session read the results
       document of the library again with its own parser, whose limit of 128 levels is meant for requests.
       One level of a triple term is two of JSON, so legal data with 62 to 64 levels made the answer an
       error. The document goes into the response as the library writes it. Rejected: a higher limit there,
       because the text would still be taken apart and put together again for nothing.
     - **A graph has no results format (#485).** `sparql_query` checked how `format` is spelt, but gave
       triples or a snapshot for `CONSTRUCT` and `DESCRIBE` before it looked at it. It asks the library for
       the document first, which refuses a graph, as it refuses the answer of an `ASK` for CSV.
     - **Hyphens in character classes as XML Schema 1.1 has them (#536).** `[^]` was a class with a `^`. The
       grammar allows that, but the text of appendix G.4.1 excludes it, so it is an error now. `[--]` stays
       valid, against the report: a hyphen before the `]` is a character, and only a range that starts or
       ends with a bare hyphen is excluded (`[--z]`). The same rules give a meaning to classes that we
       refused, such as `[a-k-z]` (their own example), `[\d-a]` and `[a--[b]]`. The test derives every class
       of up to five tokens from the grammar.
104. **A blank node belongs to one dataset, and a triple to a graph, not to an edge (0.5, second review
     of ontologies and SHACL: #464, #466, #469, #471, #480, #483).** Three of the six findings took a
     record for what it stands for: a label for a blank node, a parallel edge for a triple.
     - **Versions share the blank nodes of the last version that both contain (#466, #471).** Labels say
       how a node is described, so equal ones prove nothing. `integrate` looked for edges that both
       versions still have, and a graph with a blank name became another one when it had lost its last old
       triple. SHACL compared labels, and accepted the node of an unrelated document that is described
       alike. One module (`rdf/blank.rs`) answers both now, from the histories: a label is shared if one of
       the best common versions, which a merge would start from, has it anywhere. Rejected: following each
       node through the commits (a node that is removed and added again under its label would be new, as
       in no other part of the library); a mark in the snapshot that says where a node comes from (the
       format would have to change, and edits by hand would not have it).
     - **What cannot be known is not shared.** Documents, other lineages and what lies before a cut
       (`without_history`) have no known common version with the data. A constant with such a node equals
       nothing, so a gate says no where it said yes. The version that was cut is known on both sides.
     - **The shapes keep their version, not their labels in the data.** Results name shapes and constants
       as the shapes graph does. Rejected: new labels for the blank nodes of the shapes when they meet the
       data (results would have names that nobody has written, and other ones after an update), and
       refusing blank nodes in `sh:hasValue` (the Recommendation allows them, and they mean something
       where shapes and data are graphs of one dataset). The price is that shapes from a snapshot keep its
       history.
     - **Queries see a stand-in.** SPARQL compares node IDs, so a parameter that the data does not share
       enters a query under a label that no data has. It begins with U+10FFFF, which no label of RDF
       contains, and it is the last one in every order. So nobody has to ask whether a label is free.
       Before that it began with U+EFFFF, the last character that a label can have, and only the nodes
       were asked: a label inside a triple term of the data could be the same (#546), and the report of a
       result with both nodes made them one. Rejected: asking for the labels inside triple terms as well.
       They are in an index that costs a pass over the data, which an update must not pay for.
     - **Unions lose a triple with the last graph that has it (#480).** The conservative policy rebuilt when
       an edge went whose triple another selected graph still had. It follows the commits of a path and
       asks after each what the graphs have. Rejected: the net change alone (a triple that goes and comes
       back would count as kept, which this policy does not promise), and a count for every triple in the
       index (memory for all of them, for a question about a few).
     - **One place writes the weight of a pair (#464).** `materialize` and `integrate` put edges into the
       graph themselves and wrote the weight of the new edge over a smaller one. They ask the multigraph
       code now (`Graph::add_records`), and in debug builds every commit checks that the weight of
       each pair that it touched is the smallest of its edges.
     - **Ontologies are read by the rule of decision 103.** `align`, `repair` and `integrate` refuse edges
       that are no triples in what they read, and in what they write. The ends of a correspondence must
       be absolute IRIs, whether an ontology knows them or not (#483), so `Correspondence::triple` can
       fail. A report that cannot be written is an error and no panic (#469).
     - **A reasoner knows its numbers.** The WebAssembly answer of an index listed a million triples to
       count them. All but one of the numbers are sizes of relations. The last one, how many facts are no
       RDF triples, is counted once and then follows the updates. Rejected: leaving the numbers out (the
       Studio shows them after every commit).
105. **The conversions keep names, indexes and graphs, or refuse them (0.5, #467, #470, #472, #475, #492,
     #493, #508, #510, #522, #562, #563, #589, #634–#636, #666).** Those of decision 94 lost some of what
     they were given without an error: the values of a dictionary, the end of a name, an index, the name of
     a graph.
     - **What PyArrow and pandas made does not go through the interface between libraries.** In an Arrow C
       stream, names are C strings, which end at a NUL. A PyArrow table is read as it is, and a data frame of
       pandas becomes one, so every name stays. Others have only the stream, but most tell the names of
       their columns, and Polars and DuckDB also those of the fields in them. One that would be cut is an
       error. Rejected: refusing a NUL in every name (keys of attributes can have it, and the tables of
       `to_arrow` would no longer lead back to every snapshot), and leaving this to the documentation where
       a look at the names is enough.
     - **pandas itself says which levels of an index have a name.** PyArrow makes up names for the levels
       without one, notes a range in the metadata alone, and asks for the levels by numbers, which pandas
       takes for names where a level has a number as its name. So the levels with a name are taken from the
       index by position, and the others are not read. A level with the name of a column is an error, as
       for pandas, also where the two are equal (`set_index("id", drop=False)`). Rejected: telling a level
       without a name by the look of its field (a real name can look so), and every level as an attribute
       (row numbers on every edge).
     - **A level goes over as pandas keeps it, in labels and codes (#562).** Written out by pandas, integer
       labels become floats as soon as one row has no label, and two numbers above `2**53` became one. A
       dictionary-encoded column says the same as the level and changes no label. Labels that no row uses
       are dropped before, for they may have no Arrow type. Rejected: writing out the labels in Arrow (texts
       that are short as labels can exceed what one array addresses) and pandas' nullable types (a rule for
       every type of a level).
     - **A column of Python objects has one type, or it is refused (#562, #634–#636, #666).** PyArrow found the
       type at first, and a check afterwards looked for what it had misread: a set that became a list in the
       order of the hashes, so that the same frame had another digest in the next run, and a `True` after a
       float that became `1.0`. That check knew two mistakes and saw them in lists and dicts only, but
       PyArrow has more rules of its own. Next to a float it read `numpy.uint64(2**64 - 2048)` as `-2048.0`,
       before an integer `numpy.float16(0.5)` as `0`, and next to an integer `numpy.True_` as `1`. It kept
       the `NaN` of a `numpy.float32`, made one field of the keys `b"a"` and `"a"`, of which it read one,
       and ended the process for a list that contains itself. So the type is found here now, from the
       objects at one place after the other, before PyArrow sees them, and PyArrow writes down values
       of a type that it is told. An integer next to floats becomes the equal float, for a column needs a
       type, and without one the column is refused. What occurs again within others is written once, which
       ends the lists that contain themselves at the limit of nesting. All items of a place are looked at
       together, by the few types that they have: a column of a million strings takes 0.04 s more, in an import
       of 2 s. Rejected: attributes of the objects' own types (no table could give them back), more checks
       of the result (they would have to know every rule of every version of PyArrow), and a call for each
       cell (a look at the types of all of them is enough for most columns).
     - **A dictionary is known again by its memory, if the buffers are all of it.** The batches of a table
       share their dictionaries, and copying a large one for each small batch would cost more than the
       rows. But the buffers of lists, structs and dictionaries leave out the dictionaries in them, so
       these are read for each batch. Rejected: comparing the values (as much work as copying them).
     - **What a column holds does not depend on what it is for (#589).** The readers followed a dictionary of
       dictionaries to its values in every column. Of the checks before them, only the one for attributes
       did, so the IDs of a table were refused in a form in which attributes were read. One function now
       tells the type behind the dictionaries for all checks. Rejected: decoding such columns first, which
       writes out for every row what a dictionary holds once.
     - **A `TypeError` for a table is PyArrow's opinion of it (#563).** Its classes tell that something cannot
       be converted if PyArrow raises them. The same handler covered the caller's
       `__arrow_c_stream__`, so a counter that overflowed there looked like a wrong argument. The code of
       others now runs before and outside: the stream is made, and extension arrays of pandas convert
       themselves, before PyArrow gets the results. Rejected: `OverflowError` around the conversion of data
       frames alone, as the issue proposed (PyArrow's classes have the same problem, and extension arrays
       run within that conversion).
     - **Arguments are converted once and first.** A stream can be read once, and an object that stands
       for an `int` need not give the same one twice. Rejected: a commit of an empty graph as the check, which
       leaves the conversion that counts for later.
     - **Only a `bool` is a switch.** Functions written in Python took the truth of any value, by which
       `"false"` is true, while the native ones refuse it. A test now calls every public function with other
       values where its signature has a `bool` or a `str`. Rejected: reading words such as `"false"`.
     - **rdflib's name of the default graph names no other.** A graph with this IRI is an error in
       `to_rdflib`. Rejected: another name for it in rdflib, which nobody has given.
     - **A benchmark reports the sizes of its data**, not those that were asked for, and makes only what the
       chosen ways need, so that wheels without the others can be measured.
106. **An argument means what Python says it means, and an object says at once what it cannot do
     (#502–#504, #523, #524, #587, #588, #637–#639, #647–#649, #677).** The one reader for numbers
     (decision 88) had rules of its own: it looked for `__index__` in the object, where Python asks the
     type, and it took exceptions of the caller's methods for its own. Native objects that no pickle can
     bring back were written with two of the six protocols.
     - **Python decides which int an object stands for.** `operator.index` does, by the rules that every
       other function follows. It also makes a plain int of an instance of a subclass, without a call of
       the subclass. Weights, facts, coefficients and RDF literals start from there as well: they were
       read through `<`, `>>`, `abs()` or `int()`, which a subclass can redefine, PyO3's conversion to 128
       bits included. Rejected: PyO3's own lookup of special methods (private) and the C function
       (`unsafe`).
     - **An error belongs to whoever runs.** The class of an exception does not tell whether the number was
       too large or the caller's method failed. So the reader finds out first whose method will convert
       the object, and only the conversion of a plain int can mean "out of range". The price is a plain
       `OverflowError` for `Fraction(10**400)`, whose `__float__` raises it. Rejected: a look at the
       traceback (methods written in C, such as NumPy's, leave none) and a second call to see who fails
       (it may have effects).
     - **A method is looked for as Python looks for it (#648, #649).** Whose method will convert an object was
       read from attributes of its class, which a metaclass can make up: a rate whose `__float__` was hidden
       like that became the int of its `__index__`, and PageRank gave other scores. `pagerank` and
       `label_propagation` asked the class for `__index__`, which a descriptor can have for objects alone.
       Now `type` itself reads the order and the namespaces of the classes, nothing is bound, and all that
       happens before the method runs, for it can remove itself. The two functions read their number like
       all others. Rejected: `float()` for the conversion (it reads texts, too), and the slots of the type
       (`unsafe`).
     - **Two places where a subclass is asked.** A `float` parameter asks an int for a `__float__` of its
       own, as the functions of `math` do. A `datetime` is asked for its `isoformat()`, where
       `pandas.Timestamp` has its nanoseconds.
     - **A name is its characters (#647).** All native functions and the importers read it that way, but
       what Python looked up itself followed the class of the text. A class that ignores case got the score
       of another node, `rdflib`'s names, which equal no `str`, found nothing, and an edge key with the name of
       a graph was formatted: `Vocabulary.KNOWS` for a constant of an `Enum`. Now such a name becomes a
       plain `str` first. Entries of a mapping go to the native function one by one, where they went through a
       new dict that asked the keys whether they are equal. The test calls every function of the
       API reference with a text whose methods all make a note.
     - **`dumps` is the last chance to complain.** Whatever cannot be loaded again raises its `TypeError`
       there, with every protocol. Each native class has the method, so that the source shows it.
       Rejected: adding it to all classes when the module is imported, where nobody would look for it.
     - **Records copy, but do not pickle.** `DatalogChanges`, `CommitInfo` and `GcReport` never change, so a
       copy is the object itself. Pickles would need a second way to make them, from parts that nothing
       has checked, and the lists and dicts that they return pickle already.
     - **A pickle has the bits of every float (#587).** Protocol 0 writes floats as text and every NaN as
       `nan`. A `Diff` kept their bits there and the exception that lists its conflicts did not, so the
       starting value in it no longer fitted the version. All exceptions and all classes that hold
       attribute values keep them now, by a stand-in that is pickled in place of a NaN. It is there for
       protocol 0 alone: the others need none, and `copy` never sees it. Rejected: refusing protocol 0 for
       a NaN (such pickles exist, and a conflict is worth keeping), and a binary pickle within the pickle
       (an unpickler that admits known names only would have to admit `pickle.loads`).
     - **And one object stays one object (#637).** The stand-ins were put into copies of all lists, dicts and
       tuples. A pickle knows an object by its identity, so a list that a program kept from a result was
       another one than that in the result after loading. Now nothing is copied without a NaN. With one, lists
       and dicts are written as they are and get their NaNs once they have been loaded. Only a tuple
       cannot get anything then, so one with a NaN is written for each result that has it. Rejected: the
       function for the state that a reduction can name (it makes protocol 0 write bytes that are no ASCII).
     - **What a call says about itself is read like a parameter (#588).** The key of a sparse row, a bound in
       time and the estimate of a heuristic took `int` objects only, while the position of the same variable
       in `set_cost` could be NumPy's. They choose something, as a size or a seed does. A weight, an
       attribute or a fact becomes a part of a graph, where 1 and 1.0 differ, so that its type has to be
       plain. Rejected: taking NumPy's integers there as well (its floats and booleans would follow, and
       `from_networkx` already converts all three where they come from data).
     - **The annotation says what can stand for a number (#638).** The stubs asked for `int` and `float`
       where the reader takes whatever has `__index__` or `__float__`, so a type checker refused NumPy's
       numbers. An integer that chooses something is `SupportsIndex` now, a number to calculate with
       `FloatInput`, and a weight stays `int`. A test calls every function with objects that have one such
       method each and compares the answer with the annotation. Rejected: a type variable for the keys of
       sparse rows. Within a list of tuples it keeps mypy from seeing what the literals are for, and every
       usual call of `linear_program` would be an error. A `dict` with keys of any such type is accepted
       without it.
     - **What is made while it is read is read at once (#639, #677).** Decision 88 says so for the items of an
       iterable, but a mapping had to make all its entries first. One that makes them in one object gave
       every variable of a linear program the last coefficient, and so it was for attributes, parameters of
       queries, demands and scores. One function hands out the entries of every mapping now. It copies a
       `dict` first, which a conversion can change. Rejected: copies of the values (nobody can copy an object
       that stands for a number without asking it).
     - **The tests list what there is.** Every parameter of the API reference gets numbers of subclasses and
       objects whose methods raise, and every class of the package is copied, and pickled with each
       protocol. A class that no test knows is a failure. Three of the five defects had been within reach
       of tests that stopped early: at one method of a subclass, at `__index__`, at one protocol.
107. **What a user has not changed is not sent, and one thing is taken for one thing only (0.5, second
     review of the Playground and the WebAssembly build).** Four of its findings had one cause: a form, a
     staged edit and a list kept copies of an edge from the time when it was picked. The others were
     about values that the wrapper or the protocol took for something else.
     - **Staged edits are operations that are applied anew.** Each holds the names that it is about and
       what the user changed, down to single attributes, and the list is applied to the head whenever the
       list or the head changes. Complete edits exist only at that moment, for the commit. So unstaging an
       edit, a merge and a revert need no code that corrects others: there is nothing to correct. Rejected:
       refreshing the copies in each of the four places (the next feature that moves the head would be the
       fifth), and complete edits that are adjusted when another one goes (which part of them the user
       meant is lost by then).
     - **An edit that has lost what it is about is marked, not dropped.** It stays with the reason, and
       nothing is committed until the user unstages it. Edits are found out that way where the page needs
       the state anyway, for parallel edges. For all others the engine stays the judge, when it gets them
       together: rules that are written twice drift apart.
     - **A generated key is settled when the edge is staged**, by the engine's rule. If it were settled
       by the commit, unstaging one new edge would give its number to the next one, and an edit of the
       first would change the second.
     - **The form shows the edge that it names**, on the head with the staged edits, until the user writes
       into a field. "Set" makes the edge what the form shows, so nobody has to know what was written and
       what was filled in, and the edit keeps the difference. Rejected: comparing with what the form showed
       at first (a value could then be visible in the form, be "set", and not arrive).
     - **The page reads the notation that it writes**: JSON, and `NaN`, `Infinity` and `-Infinity`, which
       JSON lacks. Rejected: strings or tags for these numbers in the forms (a second notation, and a
       string that looks like one could not be told apart).
     - **A tagged number is a number everywhere.** `{"$int": "3"}` where an object belongs is refused like
       `3`. Rejected: refusing it for attributes only (parameters, arguments and maps by node ID are read
       by the same function, and had the same defect).
     - **Changes of a part keep the rest, in the protocol as well.** `set_parallel_edge` takes the weight,
       the attributes or both, as in Python. That a missing part means "none" can be seen in no request.
     - **Plain objects are recognized by what they inherit**, which is nothing or an `Object.prototype`, of
       any realm. All others are refused. What is not enumerable is not sent, as in `JSON.stringify`:
       frameworks keep their notes in such properties. A `Map` is recognized by its class or its tag and
       read through its own iteration, because proxies and drafts keep their entries elsewhere.
     - **More fields are read in one place** (fourth review, #633). `merge` and `mergeChanges` had spread
       their options into the request before `call` could look at them. A `Map` has no properties, so
       `implied_nodes` in one was lost, and with it the merge that RDF needs. `call` and the shorthands
       share the code that reads such a container now, once, and refuse a field that is an argument as
       well, as `call` always did for `op`. Rejected: letting the option win, or the argument (the other
       one would be lost without a word).
     - **What the page shows belongs to what the user did last** (third review, #564–#569). An answer,
       its time, its marks on the canvas and a graph that it built are one thing: the next run of the
       same tool takes them back before it begins, so nothing of them can stand beside an error. While
       the fields are only being edited the answer stays, for it is still right, and says which question
       it answers. An error goes when the page fills in the fields or another version is viewed. What the
       page has filled in by itself goes with the graph or the selection that it was for, and what the
       user has written stays. Rejected: emptying the answer at the first keystroke (whoever changes a
       number wants to compare).
     - **Whoever changes a graph goes on with it**, and whoever tries to: staging, unstaging, commits,
       branches, merges and reverts count, also when the engine refuses them, and a file that is still
       being read does not replace the graph then. A form counts as soon as it is used, before anything is
       read from it (fourth review, #629). The page refuses a timestamp that is no integer, and the
       browser a name that is missing, so neither got as far as an edit, and the file took the staged edits
       while their owner corrected the field. Looking around does not count, be it at versions or
       with queries and algorithms. Rejected: counting that too (a file that takes a minute would hardly
       ever open), counting only what succeeded (a refused commit is work as well), and a note in every
       place that reads a field (for a missing name no code of the page runs).
     - **Marks have an owner.** The last run and the live index each have their own, for one version, and
       what is cleared comes back only with something new: a run, a new index, or a commit that the index
       has followed. Rejected: marks of the index that are made whenever its version is viewed, which
       nothing could clear.
     - **Two nodes in a result are not an edge.** A node and its dominator, or two nodes that are likely
       to be linked, are marked along the edge between them if the graph has it and with a dotted line
       otherwise. A search against the arcs marks the arcs that it followed. Of the scores for all pairs
       without an edge the ten best are drawn. Rejected: the arc in the opposite direction (it says that
       the node dominates its dominator), a line for every pair, and no marks at all.
     - **A selection is the question.** "Use selection" takes the selected nodes as they are, one node as
       both ends if it is selected as both, and fills in arguments that can be left out as well. The page
       proposes nodes only where one is needed and none is selected. Whether an algorithm takes the same
       node twice is for the engine to say, and a test asks it about every one. Only flows and cuts
       refuse; for them the page proposes a second node, and says so. An algorithm that is merely chosen
       gets the selection only if the viewed version has all of it. In a graph with one node that node is
       both ends, and the page says that a flow or a cut lacks another one (fourth review, #660). It had
       proposed "b" for the second end, its example for an empty graph, so in the first graph that somebody
       makes most proposals failed unless the node was called that.
     - **A new node gets a free place where the user looks**: beside its neighbours, or else in the middle
       of the view, at a distance at which neither it nor its name covers another. The view stays unless
       the node would be outside of it. A graph that an algorithm has built has places and a view of its
       own, so the way back leads to the former ones. A layout that is still moving the nodes gives way
       to the user, who may drag one or zoom meanwhile. Rejected: random places (some were outside, some
       on top of each other), and showing the whole graph after every node (the user's own view would be
       gone).
     - **A place belongs to a node that some version has, or that is staged** (fourth review, #671). The page
       kept the places of nodes that were staged and taken back. The next one of that name appeared there,
       wherever the user looked by then, and was invisible even after the commit. When a node is staged no
       longer the engine is asked whether any version has one of that name; if none does, the place is
       forgotten. One that comes back to its place in an older version is shown there. Rejected: a list of
       the nodes that are only staged (each drag, commit and merge, and the copy of the places for a
       derived graph, would have to keep it right).
     - **Whether a view shows the whole graph is a fact about that view** (fourth review, #630). The page
       had compared the view with the last one that it had fitted. A look at a derived graph, an arrow key
       and a click that trembled by a pixel all made another view, so the graph no longer followed the size
       of the window, and in a narrow one 15 of 26 nodes were outside. The view says now for which canvas it
       shows the whole graph, wherever the user has been in between, and only moving or zooming it ends
       that. The page fits such a view again when the canvas has another size, when a part of what it draws
       would be outside, such as after another branch is checked out, and when the keyboard gets to a node
       that was dragged out. The smallest scale for zooming is 0.1 or that of the whole graph, whichever is
       smaller: a large graph in a small window needs less than 0.1, and "−" had made it larger there
       (#685). Rejected: fitting it with every change (the picture would jump although nothing is hidden).
     - **A graph that an algorithm has built lives as long as something leads to it** (fourth review, #631):
       the view, the panel that offers it, a branch, or arguments that name it. The page proposes the viewed
       graph as the one that `is_isomorphic` compares with. The run released what the panel had offered
       before it read its arguments, so after a step back to the branch the proposal failed. Whenever one of
       the four changes, the page asks all of them, and releases what none has. While the arguments cannot
       be read they may name any. Rejected: holding the graph for the length of the run (pressing "Run" once
       more would fail), and proposing the graph that is viewed after each step (it would always be compared
       with itself; to go to another version with the arguments in place is how two are compared).
     - **A proposal is for the graph that is viewed.** What it was made of, the selection of that moment
       included, is kept, and another version gets the same proposal with nodes that it has. After a look
       at an older version the arguments are the former ones again. What the user has written stays.
     - **Which algorithms give nodes a number is written down** (fourth review, #632). The page had taken
       every list of pairs for that if the first of each was the name of a node, and in a graph with nodes
       named after the 16 kinds of triads the census of the whole graph became a ranking of nodes. The
       canvas and the table ask the same list now, so `hits` has a table, too. A test finds out from the
       engine which algorithms belong there: it runs each on a graph and on the same graph with other
       names, which the names of nodes follow and those of triads do not. Rejected: naming the one
       exception (the next algorithm that returns pairs would be the second).
     - **Which cells are nodes is for the engine to say** (fourth review, #686). In the rows of a query a node
       is its ID, a text like any other, and the page had marked every node that was called like some cell:
       with a node "hub", a query for the attribute `kind = 'hub'` marked that one. The planner knows which
       variables of a statement are nodes or relationships. So `query` and `execute` say it for each column,
       also for IDs, for lists and for what `WITH` hands on, and the page marks these cells only. Where the
       statement does not say it, nothing is marked. Rejected: asking the values while the query runs (the
       examples of the page return `id(n)`, which is a text by then); a type for every expression (nobody
       asks for the others); a field in the public results of the Rust library (it would break who takes
       them apart, so a hidden function plans the statement again, which takes a few microseconds); and a
       note that the page marks whatever is called like a node (it would explain the defect, not end it).
     - **A guaranteed bound is rounded up** (fourth review, #690), as in the reports of the benchmarks
       (decision 109, #640). The page rounded the L1 bound of a PageRank index to the nearest three digits, and
       for four of its ten samples promised more than the engine does. The bound of a search in the Resilience
       Lab was rounded up already. The times and gaps that were measured there are the longest and the largest
       now, where the page had said *at most* and *up to*.
108. **A page has one place for each fact, and says what that place says (0.5, second to fourth review
     of the demos).** Decision 91 gave the parts of a page one source where they contradicted each other. The
     second review found the same defect one step further out: between the page and its worker, between
     the ways that lead to one version, and between a sentence and the report that it describes.
     - **The network in Constellation's worker is the only owner of the state.** The page had a copy, and
       what a click meant depended on which of the two had changed last. Commands are numbered now, carried
       out in their order and judged by the state that they find; a frame tells the whole state and the
       last command in it. A command says what is wanted (a city, a step), not where it stood on the
       screen. Rejected: waiting for the answer to each command (a key held down would be as slow as the
       slowest frame); correcting the page's copy where a finding showed it wrong (three places, and
       the next control would be the fourth).
     - **A version has one state, however one gets to it.** A table that is due at a multiple of 15
       seconds comes into use with the next change, so it belongs to versions like everything else that the
       page says about them. A branch begins when its version was made. Rejected: the clock as part of the
       state (one version would then have two tables, and its number would not say which); a refresh as a
       version of its own (the numbers would depend on the mode). The costs: a table comes 0.6 ms late on
       average, and in a network where nothing changes any more it would never come.
     - **What stands still is computed from scratch.** The index that follows the changes gives a shortest
       route, and of two equally fast ones it can keep another than a new index takes. While the network
       moves nobody can tell; but a version that was the newest one when the clock stopped had one route
       then and the other when somebody came back to it. So it gets a new index at rest, like the versions
       of the past.
     - **The Studio counts statements, not properties.** An annotation is what a reifier of a triple says.
       The model keeps most of them as attributes of an edge and some as triples, so a query over either
       part miscounts, and one over names takes ordinary data for annotations. SPARQL has one view of both,
       which is the view of the exported text. Rejected: counting in the text (once per format), and
       knowing in the page how the engine divides them. The price is an export with entailments that takes
       about 50 ms longer, for the first SPARQL query on that version.
     - **Two numbers of triples have two names.** The export said how many triples the version keeps, 5,204,
       beside a text of 6,392. Its number is that of the text now, *triples written*, and the other one
       stands beside it as *triples kept*, which is also the name of the column in the history. Rejected: the
       number of the text everywhere (the reasoner counts what is kept, 5,204 asserted and 12,268 inferred
       triples, and a difference between versions shows an annotated triple as one change); counting the
       annotations apart (a version keeps some of them as triples, which would then be missing from its
       own count).
     - **A decision is about the version that was on display.** The third review lost a curator's note: the
       Studio resolved a conflict that was found between two versions on the branches, one of which had
       moved on, and wrote the old values over the new ones. A conflict goes with its two versions now, a
       repair with the version that it was computed for, and accepting or rejecting a correspondence with
       what the row said. The method that writes compares, not the page, and writes nothing if the head says
       something else. Rejected: merging again without a word when a branch has moved (whoever has read the
       choices once would not read them again); refusing every action while an older version is on display
       (what has not changed since can be decided there). A row says three things about a correspondence, and
       a rejection takes away all that is said. So a decision compares everything that the two versions say
       about the axiom, as SPARQL reads it, whether the page shows it or not (#624). Rejected: comparing only
       what would go (whoever decides would not learn that somebody has made a claim about the axiom since).
     - **A row says how much it leaves out (#689).** It has columns for three things, and a rejection takes
       away all that is said about the axiom, so a comment or a second reviewer went without the page having
       shown them. The row says now how many statements there are beside those in its columns, and lists
       everything on demand: what goes with the axiom, and what others say, which stays. A repair removes
       axioms like a rejection and says the same. The standing query counts what an edge says, and what is in
       triples was read for the table before, so the table takes 3.2 ms as it did. Opening a row asks for
       what is said, which takes 1.2 ms. The price is that a commit which adds a statement to the annotation
       in an edge changes the row of the correspondence, and the history counts it as removed and added.
       Rejected: everything in the table (12 ms for 297 rows, most of which have nothing to add); the number
       of those statements alone that would go (whoever decides should know what others say, and it takes a
       search for every row); a question before every rejection (one more step each time, for what an undo
       brings back); a query of its own for the edges that say more (1.4 ms for every table), or an index for
       it, which every version would pay for.
     - **A resolution is one step, and a side is all of a triple (#626, #628).** It takes up to two commits and a
       merge. When the second commit failed, for example because a triple came back whose terms had gone,
       the first one stood, and the same conflict could not be resolved any more. All three versions are
       made with their indexes now before the first one is published. What gives way takes over the part of
       the difference between the two versions that is about the conflicting triples and their own
       annotations (`apply_diff`, so terms come and go here as well). Annotations that an edge cannot hold
       used to stay, whichever side was kept: a correspondence had the words of both curators if one of them
       had named a source by its IRI, and one word if the source was a text. The table shows for each
       version what belongs to its side and, below that, what merges by itself. It called a side "absent"
       and left it at that, even if a reifier with a name said there why the triple had been withdrawn.
       Rejected: undoing the first commit when the second one fails (the history would have it, and the
       watched query would have seen it); letting such annotations stay (what a choice means would depend on
       where a version keeps them).
     - **The Studio's objects say what the graph says.** A correspondence was a pair with a text for its
       matcher. The graph has axioms, two of them on a pair now and then, and annotations of any terms. A
       matcher in English stopped the whole page, and a second annotation or an IRI hid the confidence, so
       that a repair took a doubtful axiom for certain. A row is an axiom now, with all values of what the
       studio reads, and the engine gets only what it compares or weighs. The standing query gives what the
       edges hold, and another query what is in triples; it costs 0.4 ms on a version without any.
       Rejected: reading the alignment with SPARQL alone, which sees both alike (3 ms for every version, and
       nothing left that follows it); the literals' texts in place of the terms (`"1"@en` is no
       confidence); refusing such annotations (they are RDF like any other). The studio had a pattern of its
       own for what is a number, one for all datatypes. By that, `"0.01"^^xsd:integer` was 0.01, and the repair
       removed a correct correspondence for it and kept the false one (#627). The engine says now what a
       literal is worth, with one question for all rows, and none if every confidence is an integer or a
       double. Rejected: the texts and ranges of sixteen datatypes in the page (a second place for one fact).
       The example queries were left behind: those in Cypher read edges alone and named no curator for an
       axiom with two annotations, and the one in SPARQL counted annotations for axioms (#661, #664). They
       are held against the lines of the text now. The Cypher example that names curators joins an edge with
       the reifiers of its triple, which takes 3 ms; the one that is the standing query still reads edges
       only and says so. Rejected: the join in the standing query, which every version would pay for.
     - **A term is there as long as a triple has it.** The engine keeps a node until somebody removes it,
       RDF knows no terms but those of its triples, and the writers refuse a graph with others. A rejected
       correspondence could leave its ends behind. Two branches that each took other triples of a term, such
       as the year in which two patients were born, merged without a conflict into a version that no format
       could write, nor any version after it. What the studio writes takes such terms along now, and its merges
       and undos say that nodes are implied by their edges (decision 112). At first the studio did that
       itself: it made such a merge again with a version of its own, from which the terms were gone, so the
       merge recorded a version that nobody had made. Rejected: a commit that tidies up after the merge
       (undoing the merge would be refused then, because its triple comes back and the term does not);
       leaving such terms out of the text (it would not have the content of the version).
     - **What the Studio writes is an update like any other (#625, #626, #659).** Its decisions were edits of
       nodes and edges, and it did for itself what the engine does for every update: bring the terms of new
       triples, take those along that have none left, and keep an annotation in an edge or in triples. It
       missed cases of each. An accepted axiom could have the curator's word in its edge and another
       annotation in triples, which is not what a reader makes of the text, so the promise of the export view
       did not hold. A correspondence whose entity had lost its last triple could not be accepted. And looking
       for terms without triples took the square of their number. Accepting, rejecting, a repair and the steps
       of the scenario are SPARQL updates now, and all that the page knows is what belongs to a triple: what
       blank nodes say that are about it alone. A decision takes 4 ms for that; the digest that every commit
       computes takes 6. A merge puts together what two versions keep, so the page says what its promise
       covers. Rejected: labels and folding in the page (a label is a hash of
       the canonical form of all that is said about a blank node); writing and reading the whole text at every
       commit (it would also change what the decision is not about); a second commit that puts a merge in
       order (undoing the merge would be refused then).
     - **A name belongs to a version.** The page had one map of labels, from the documents that it starts
       with, so a renamed class kept its old name everywhere, beside the new label in the same row. Every
       name is asked for with its version now. The first version takes a query over all labels, 2.4 ms;
       the next ones take the map of the last version before them that has one, corrected where the
       difference between the two touches a label, which takes 0.01 ms to find out. Rejected: a fourth
       index that follows every version (each commit would pay for names that no view may ask for); a
       query for each name (some views show a thousand).
     - **A field stands where somebody has put it.** A view is drawn anew after every action, and its lists
       went back to their first entry: a merge of Alice's branch where Bob's was chosen, another commit undone
       than the one that was read about a moment before. Choices that only an action reads are kept by the
       ID of their field; the text of a query is its own even when it is empty, and an example is put there
       only when one is chosen.
     - **A list has what its label says, or says what is missing (#662, #668, #672).** The pairs that the aligner
       missed were shown without those that the version holds, a difference between versions was cut after
       1,000 changes, and the box for an undo had a list of its own of the kinds of commits that it offers,
       without the undos. The first and the last one show what the model has now: the reference without the
       proposals, and every commit that `revert` accepts. That includes those of the pipeline, so the box
       suggests the last commit and not the first one. A difference is still cut, because it can have many
       thousands of rows; its caption says so, and a button shows the rest. Rejected: an undo that spares the
       pipeline (one more rule, for something that a second click takes back).
     - **How a value is shown decides nothing.** The page looks up whether a text is a node before it reads
       it as RDF, and its reader takes everything that is no literal for a text. A standing query ends when
       the engine cannot follow, and for no other reason. Names that come from a query are looked up
       among the own properties of a row, because every object inherits `constructor`.
     - **A sentence about a report says what the report proves.** The Lab's page was written for the report
       on the site, and other parameters made its sentences false: a search that was skipped or stopped, a
       sample without a floor, a single year. The sentences that depend on parameters are functions of the
       report in a module of their own, `claims.js`, which Node.js checks for every case without a page.
       What is only bounded is called a bound and is rounded up. Rejected: sentences in the report (it is
       data for other programs too); refusing the parameters (a run without the search is the quick one).
       The Studio had such a sentence about its merges, that two coherent branches met in unsatisfiable
       classes, written for the order in which its scenario is told. It asks the reasoners of the two
       versions now, and lays to the merge only what neither had.
     - **A benchmark compares what is promised.** A standing query with `ORDER BY` promises an order, so it
       is compared as a table, while reasoners and validators promise sets. Both demo benchmarks take the
       median from one function. The published figures stay as they were measured, with a note on what the
       old median was.

     The third review found figures that were right for another moment, another year or another network than
     the one on display, or that counted something else than their labels said.

     - **An animation has no time of its own (#570).** While an event strikes, the Lab's map still shows the
       state before it, and the counter of lost pallet-days took that state without the days that it had
       lasted: 4,643 became 1,526 for the length of a strike. The day of the strike counts for every figure
       now, whatever the picture is doing; the counter stands still and never runs back.
     - **Where nothing is lost, the page says so (#593).** The charts were made for a report with losses. In
       one without, the exceedance curve was drawn from divisions by zero, two tables were empty, and a
       minimum cut was unique "in all 0 events". A chart or a table of losses that has none is a sentence
       now, and a scale has a length however small the largest loss is. The browser test goes through every
       view of such reports, and of one with a single lost pallet, and looks for values that are no numbers.
     - **A percentage says of what (#607).** The exceedance curve gives a share of the events and was
       labelled with the total demand. It names the events now, and the cards that give a share of the
       demand say that.
     - **The report rounds nothing away that the page would show (#572).** The median of an even number of
       flows can lie halfway between two counts, and it lost that half on its way into the report: 31,191
       paths instead of 31,191.5 on the site. The page decides how much of a number it writes, and writes a
       half where there is one.
     - **A rank stands beside the figure that was ranked (#573).** The simulated years are ranked by the sum
       of what their events lose one by one, and a year shown on the map loses what its events do together:
       in one report 99,655 pallet-days, which 8 of 500 years exceed, where the sentence promised one in 100
       at most. The rank is given with the sum, the place in the chart follows it, and the replay's amount
       stands on its own. Rejected: ranking by the replayed loss (every one of 10,000 years would have to be
       followed day by day).
     - **An intact network serves its customers (#571).** The Lab calls every pallet that does not arrive the
       loss of an event: in the risk, the annual loss, the replays and the captions. The generator kept that
       promise for its first version only. In small networks the depot that closes or the ferry that retires
       left customers short before anything had happened, 341 pallets a day in one of them, which the page
       began without and then counted to the last day of the year, and the report to the last repair. A
       quarter widens the lanes in the way now and says so, and a run that still finds an undamaged network
       short ends with an error. Rejected: carrying the shortfall through report and page (each figure would
       need a second one, of what the event adds); a scale of the trunk lanes that suits every version (it
       does not help a depot's feeders, and the first version would change for the sake of a later one);
       refusing such seeds (small networks are the quick ones). The page's tests take small reports, too.
     - **Two counts that are compared count the same thing (#603).** The lazy greedy evaluated 10 merged plans
       "after the standalone ones instead of 79" of the greedy planner, whose number had the 17 standalone ones
       in it. The report gives both from the same start now, 10 and 62, beside the total.
     - **Counters of the run and of a planner do not mix (#604).** The diagram of the portfolio called the 154
       successful merges of the whole run the ones that the greedy planner had tried, and gave that planner's
       conflicts beside them. All its numbers are the planner's now (89 tried, 6 kept, 2 conflicts, the rest
       evaluated and passed over, or over the budget); the run's counters say that they are of the run.
     - **A parameter is shown as it was given (#605).** Beside "run it yourself", a seed beyond 2^53 stood
       rounded, and the rounded one makes another network. The page reads such integers as BigInt, as the
       WebAssembly wrapper does. Rejected: a second field with the seed as text (the next large parameter
       would need one, too, and reports that exist would stay wrong); the source text that `JSON.parse` hands
       to its callback in newer browsers (older ones would go on rounding without a word). The view gives the
       whole command now: with the density missing among the parameters, no digit would have helped.
     - **An error that cannot be estimated is unknown, not zero (#606).** The spread within the strata gives
       the standard error, and a stratum with one event has none to show. Such strata were left out of the
       sum, so a sample with one event in each had an annual loss of 29,541 ± 0; another gave 25,315 for the
       same network. The estimator returns nothing then, the report `null`, and the page says why and what
       would help. A spread of zero that two or more events show is still ± 0. Rejected: pooling strata with
       single events (an upper bound at best, and the reader would have to know which); an error of the other
       strata alone (too small, and it would not say so).
     - **The version that somebody has chosen stays until he chooses another (#574).** Showing a line went
       by the clock, and the clock stands for the last version of its microsecond. So a click on the line
       that was on display already, or dropping the branch beside it, moved on from version 18,239 to
       18,240. Showing a line again does nothing now. Another line keeps the version, too, if both have
       it, for it is the same one there; only if not, the clock decides. A new branch still begins with
       its own version.
     - **A comparison belongs to the tables that it compares (#575).** What the failures mean for the
       cities was computed five times per second and kept. After a pause it was of a moment before; after
       another city or mode was chosen, it was of routes that nobody saw any more. At rest it is computed
       for the frame that it goes into. While the network runs it may be 200 ms old (in a storm it takes
       two of them), and any command makes it void, whatever the command does: a list of those that matter
       would be one more thing to keep complete. The card of a city, whose latency stayed that of the
       click, follows as well.
     - **The example follows the rule of the page (#590).** "A version has one state" had changed the page and
       not the Python example, which went on replacing a table at the very moment it was due, so at 15, 30, 45
       and 60 seconds the two told of different routes in the same version. The percentages of the guide are
       by the page's rule now, 13.6% instead of 13.3% for a table of 15 seconds. Both languages check the same
       list of 241 counts, and the guide's table is compared with what the example prints. Rejected: calling
       them two policies (the guide offers the example as the page's measurement).

     The fourth review found that some of these rules did not hold everywhere.

     - **What an old table says does not depend on who looks (#645).** The example computed a table when
       somebody looked at the very moment at which it was due, and put it to use at a later look. After a
       look that came too late there was none, and a look when the next one was due replaced the one that
       still waited. The bundled run looks four times per second at 1,700 changes, so its figures were
       right; whoever looked only when a table was due found 57 cities cut off after 30 seconds instead of
       28. Now the time of the version says which table it has, and `as_of` finds the version for which that
       is computed; `look` is not told the time any more. The history has to reach back to that version, so
       the example looks before it cuts its history, and a table that nobody can know any more is an error.
       Rejected: only putting the waiting table to use before the next one is computed (a look that misses
       the moment would still find none); showing every version to the tables (a call per change, in the
       loop that is timed).
     - **A way that is only drawn is no route (#646).** An old table keeps the way to a city that is cut
       off, so that the page can draw it in red. It was in the field of the routes, and every reader had to
       know that. *Cut the first hop* did not: it reported a satellite that had failed before, let the
       network run on, and began a new branch, which had forgotten the rest of the storm. The list of the
       page did not either and counted hops beside "cut off". The field has a route or nothing now, in every
       mode, and what is left to draw has one of its own. Rejected: asking in the worker whether the route
       is whole (the next reader would have to ask again). The other way to lose the rest of a storm was to
       take out a satellite that it had reached before the click: nothing changes then, because nothing is
       left to lose.
     - **The launch is a version, too (#676).** The page counted the changes that are kept, and called them
       the versions that can be opened. The launch has the number 0 and can be opened like the others. So
       the count was one too low until the launch was too old, and a page that waits for somebody to press
       play offered 0 versions while it showed one. It counts the numbers that can be opened now. The
       versions made so far have the launch among them as well, or more could be opened than there were.
       Rejected: a note "besides the launch" (the count stands in three places, one of which has no room for
       it).
109. **Evidence says how it was made, and a check comes to its end (second review of 0.5: #486, #487,
     #499–#501, #505, #506, #513, #514, #519, #520, #525, #526, #530; third: #577, #581–#584, #595, #596,
     #602; fourth: #640–#642).** The checks that decision 89 had
     added looked at less than they claimed, and one of them could wait forever.
     - **A time limit holds for everything that comes from a command**, also for what it leaves behind. On
       Windows a job object has all of these processes, because a command starts suspended until it is in
       there; elsewhere a process group has them. The job also ends them when somebody ends the script itself;
       the group does not, so there the script answers to the signal. A process can leave its group, so the wait
       for the output after the limit has an end as well, and the result says that something may still run.
       Rejected: `taskkill /T` (it looks for the children of a process that may be gone), and the output in a
       file (a command would count as done while its children still write). The errors of the commands inside
       a check were in a file all the same, so a check passed while a process that had nothing but them went
       on (#641). They have a pipe of their own now, and a command is over when both are closed. Rejected:
       waiting until no process of a command is left (a compiler may start a service for the next builds,
       which has neither, and every step would take its whole limit).
     - **Every step has a limit, not only those where somebody thought of one**: half an hour, an hour for the
       two that take 18 minutes, five minutes for a mutant, which may loop by its nature. The jobs of CI
       have several times that, and a test compares the two. A mutant that is ended is not caught, because
       nobody knows what its run would have shown. Logs and summaries are written on the way, for a run
       that is ended from outside.
     - **A check inside the script only computes and asks** (#581). It is a thread, and nobody can end a thread:
       at the limit the run went on, and so did the command that the thread waited for. All commands of the script now
       go through one function, which gives them what is left of the time of the check, and ends them. What
       changes files is a command of its own, such as the installation for the coverage run. Rejected: a
       process for every check (they use what the script has read), and a list of the running processes for the main
       thread to end (the other thread could start the next one in between).
     - **No two runs share a directory** (#582), of evidence, of kept artifacts or of a benchmark that names itself.
       The time in a name is not enough: two runs of the same second wrote one summary and the same logs, and the
       result of one stood in the evidence of the other. A run takes its name by making the directory, and a name
       that is taken gets a number. Rejected: a random part or the process ID in every name, which people type and
       sort. An explicit `--run-id` of a benchmark is written anew, as before.
     - **A package holds what git tracks, byte for byte, and what the build is known to add.** A list of
       required files had been forgotten when a module was added. Rejected: whatever lies in the source
       directory (maturin packs a stray file there, and the check would find it right), and the names alone (an
       earlier build has the same). The fingerprint of the evidence stays a list of inputs, as it covers
       changes that are not committed. **What an installer refuses, the check refuses** (#595), and says why
       instead of failing with an exception. `RECORD` was read as pairs of name and digest, so a row that uv cannot
       read passed. The rules come from a comparison with uv and pip on 43 altered wheels; they are written down
       in the script, because the check runs without either.
     - **What is measured is read from what was checked.** The evaluation of the ontology matcher takes the
       documents from the bytes whose digest its report names. Rejected: a cache under the digest of its source
       and the version of the converter; reading everything again takes four seconds.
     - **A report is compared with its headline**: threads, environment, build of the library, graphs, profile
       and seed of the library benchmark. What older runs did not record is not held against them. And there is no
       report of nothing (#577): settings that measure nothing are refused before the run, misspelled parts among
       them, and an earlier report stays until everything that was asked for has been measured. The benchmark of
       the cancellation accepted timeouts that the library refuses, and reported that every call was in time.
       What a benchmark calls equal is equal as its own library sees it, Arrow tables with their schema (#583): the
       two ways to export edges were compared after a conversion to lists, which hid other types and another
       order. A bound in a report is rounded up and has its definition with it (#596): the largest difference from HiGHS
       was called relative, although it is divided by max(1, |optimum|), and was above the published bound. It
       is computed from the exact optimum as well, and rounded once, at the end (#640): an optimum that became
       a float first took a small difference with it, so three programs, one of which differs, got the bound 0.
       A number that was measured, and rounded to the nearest digit, is not called a bound: the largest L1
       difference of the GPU kernels had an *at most* before it.
     - **A report prints what the run wrote** (#642). The report of the library benchmark checked the times of the
       cases and not those of the adjacency view, which stand below them, so an edited file could give a negative
       time or the name of another graph. Every number that a report takes from a file has to be possible now,
       and to agree with what else the raw data say. This cannot find a number that somebody has made up well, so
       a run ends with the SHA-256 sums of its files, and a report refuses a file that has another one. The
       run says that it has sums, so that they cannot go missing unnoticed. Older runs have none; their reports
       come with a note. The work of the index updates is called deterministic, so it has to be the same in every
       repetition. One old run fails that; its updates depended on hash order, and it had been superseded for that
       reason. Rejected: signatures (who makes evidence up on purpose has the key as well; this is about edits
       and mix-ups), and digests in the manifest alone (it is printed, too, and would have none itself).
     - **The API reference is read from the sources and compared with the installed package**, names, kinds and
       defaults of all parameters. So the site needs no build of the extension, and a construct that the
       generator does not know cannot show a wrong call for long.
     - **A name of another library has its module in front**, in signatures and in the text (`rdflib.Graph`). A
       bare name leads to the entry of this package.
     - **The decision log stays a list with written numbers.** The site shows them and links the references;
       GitHub needs the entries in order. Rejected: a heading for each decision and links with anchors in
       the sources, which change the lines that every open branch appends to or refers from.
     - **Checks of what the last merge puts right are expected failures until then.** Branches that add
       decisions and mutation controls side by side leave the log in the order of the merges and the totals
       behind. `unittest.expectedFailure` fails the suite once such a check succeeds, so the mark cannot be
       forgotten after the work, only with it. Rejected: tests that fail in every branch until the last one
       is merged, among which other failures would go unnoticed.
110. **Indexes go by IDs and sizes, and limits are exact (second 0.5 review of the core engine, #532,
     #534, #538–#540).** The corrections of the first review had stopped short: two of the indexes worked
     in the order of the IDs, sums were exact if no cost had a fraction, and the sizes of products left
     out what loops add.
     - **No handle decides what an index does (#532).** A handle is the place at which the lineage first
       saw an ID, so it depends on branches that are long dropped. Builds now start from the nodes,
       updates take their changes, and searches break ties, in the order of the IDs, and a budget grows
       with the nodes and edges of the version instead of its largest handle. A test follows every kind of
       index along random histories on two lineages that differ in dropped branches only, with budgets
       small enough to run out, and compares modes, reasons, counters and results. The price is a sort of
       the changes, and a table of ID ranks for the first build of a lineage that has none (strong
       components of 200,000 nodes and a million arcs: 264 ms instead of 185 ms, once). Rejected: new
       handles for small branches (see decision 84); calling the counters approximate (they also decide
       between an update and a rebuild, which differ in seconds).
     - **The storage still follows handles.** They are the indexes of the persistent vectors, so which nodes
       share a block (`copied_blocks`), and how many writes pay for a dense array as long as the largest
       handle (`densified`), depends on them. Neither changes a result or a decision to rebuild.
     - **A repair may cost what the search can cost (#532).** Repairing the certificate of a strong
       component reads the list of one end of the removed arc, a search from the other end perhaps two
       entries. A repair therefore reads at most 64 entries more than the shorter of the two lists has.
       Before, it could take half of what was left of the budget, so an update that removed arcs at
       several hubs ran out of it and rebuilt. Rejected: no repair at hubs (the component would lose its
       certificate, and every later removal would need a search).
     - **Small residuals are scaled, not watched (#538).** Near the smallest float a push rounds as much
       into the residuals as it takes out, so the push method went round in circles. Residuals, thresholds
       and scores are kept times 2¹⁰⁰⁰, and the smallest `epsilon` takes the pushes that the method needs
       in exact arithmetic. Rejected: an error when the residuals stop shrinking (there is a right result);
       a smallest `epsilon` (it would depend on the weights).
     - **The graph decides how Dijkstra adds real costs, not the search (#540).** It adds exactly if the
       largest whole cost times the number of nodes exceeds 2⁵³, whatever other costs there are; below
       that, float sums of whole numbers are exact. All functions therefore compare the same paths in the
       same way. Rejected: exact sums along the paths that a float search found (it can find a wrong path
       or cross a cutoff); exact sums for every graph (slower where they change nothing).
     - **A size check counts exactly, or the memory is asked (#534, #539).** The edges of a product follow
       from the degrees and loops of its factors, so the check has no margin that a loop could slip
       through. Where only the computation tells the size, as for `transitive_closure`, memory is reserved
       in a way that can fail. Both raise `LimitExceededError`, and so does a generator whose graph no
       version holds.
     - **A table that grows with the square of the input is asked for before the work starts (#680).** Rust
       ends the process when an allocation fails, and a layout of 150,000 nodes needs 180 GB. Functions
       with a dense matrix, and scores for all pairs without an edge, now ask for all that they keep at a
       time and raise `LimitExceededError`. Distances of all pairs ask for the least that the result holds,
       an entry for every two nodes that reach each other. What a `cutoff` or a search will find cannot be
       told beforehand, so since #779 they also ask before each row, for its entries and for the nodes on
       its paths. Rejected: a largest number of nodes (it depends on the machine); allocations that
       can fail everywhere (those of Python's objects cannot).
111. **A ref is read, asked for its name, and read again (issues #537, #541, #542).** Decision 85 made ref
     names exact. But a reader asked how a file is spelled after it had read it, and took "no other
     spelling found" for proof that the file system tells case apart. When somebody deleted the file
     in between, `MAIN` held the commit of `main`, and the lock file of `foo` was a corrupted ref.
     - **An answer counts only for the file that was read.** So the file is read again after the
       question, and if it is not the same one, the look starts again. Readers need no lock for
       that, which they could not take without the right to write. On POSIX, device and inode number
       are proof, because the first file stays open and no other one gets its number. The standard
       library tells no such number on Windows; there the content and the time of the file decide,
       and writers set that time from the precise clock, since the file system's own stands still
       for milliseconds. For files of earlier versions one gap is left: two changes of the spelling
       within one look and one tick of that clock, with the same commit at both ends.
     - **Only what the file system affirms is proof.** Windows and macOS tell the real name of a
       file. They are asked with the other spelling, because Linux only repeats the question, and
       what they say counts below `refs` only: behind a link it is the name of another directory.
       "Not found" is proof only on POSIX, where the file was there all the time. In all other cases
       the directories are read.
     - **`refs` looks at refs in groups**, and reads their directories once for each group. Asking
       for every ref alone made it quadratic where nobody tells real names: 4 seconds instead of 0.3
       for 2,000 refs behind a link. The groups are small on POSIX, where their files are open
       meanwhile.
     - **Writers that create refs that exclude each other give way to each other.** `a` and `a/b`
       cannot both exist, nor can `main` and `MAIN`, but they have different locks (the latter where
       file names tell case apart). Two writers that started together created both spellings, and
       `a` and `a/b` ended in an error of the file system. Now each one creates its lock first and
       then looks, for the locks of all refs that would exclude its own before the refs themselves.
       So at least one of them sees the other, and starts again after a pause of random length.
       Rejected: one lock file for all spellings (for a ref `MAIN`, an earlier version would hold
       another lock than this one, and a move could be lost), and one for all creations (a writer
       that crashed would stop them all).
     - **One rule for all pairs (#542).** The first version of this knew other spellings only,
       because that was the finding, and the next review found the same mistake one step further on.
       What excludes a ref follows from the two names, so one function answers for all of them now,
       and one table tries every operation beside every state of another ref against a model that
       knows the names only. It found what no review had: a crash leaves the temporary file beside
       the lock, and the two were taken for a ref.
     - **What others do in between is no error of the file system.** A directory can appear in the
       place of a ref, a ref in the place of its directory, and a directory can go. The kind of the
       error tells these cases, and the writer starts again; a look at the directory afterwards
       would be about another moment. Earlier versions do not look for locks, so this is also how
       one gets along with them.
     - **An interrupted deletion is waited for (#612).** Windows deletes in two steps: a file or directory is
       marked, and it is gone when the handle that marked it is closed. In between everybody else is told that
       the access is denied. Operations were repeated for about a second, but a writer that loses the
       processor between the two steps keeps the others out for longer: 2.7 seconds beside 40 busy threads
       on one processor, and longer than a second on a CI machine. Now they go on for up to 10 seconds, the
       time they wait for a lock, as long as there is something of that name. Where nothing is there, the
       caller may not create it, and says so after a second as before.
     - **What is in the way has the name that it is said to have (#691).** The names around a new ref are
       looked at one directory after the other. Another writer could replace the directory `a` by `A` in
       between, and the refused writer was told of a ref that had never existed. What is found is
       looked for once more under its name, and if it is not there, the look starts again.
     - **A lock left behind stops the names around it.** `a.lock` keeps `a/b` from being created
       until somebody deletes it, which the error asks for. Rejected: ignoring it once there are
       other refs below `a` (one more rule, for a lock that can hardly come into being then), and
       deleting old locks (a writer can be slow).
     - **One commit ID is not a list of them.** For Python and its type checkers a `str` is an
       iterable of `str`, so `gc(keep_commits=commit_id)` is an error only because `gc` says so. An
       empty text used to keep nothing. `Graph.add_nodes("abc")` still adds three nodes, as in
       NetworkX, because there the characters are IDs. Nor is `None` an empty list (#665): it is what
       `get_ref` returns for a ref that is missing, and with it `gc` deleted what the caller wanted to
       keep. Where a signature says `()`, only leaving the argument out means that.
     - Rejected for reading: finding out once whether the file system ignores case (directories of
       one file system can differ, and links lead to others); opening ref files on Windows so that
       nobody can delete them meanwhile (many readers would hold up a writer); taking the lock of
       the ref; and writing the name into the file (a format that earlier versions cannot read).
112. **Nodes can be implied by their edges where changes are combined (0.5, #611).** RDF was said to merge
     like any other graph, and it did not. The three-way rule decides about nodes as about edges, but a
     term of RDF is there as long as a triple has it. When one branch deleted the last triple of a term
     and another one used the term, that was a conflict about something that neither had changed. When each
     of two branches deleted one of the last two triples, the merge kept the term without a triple, and
     no format can write that version, nor any later one. `implied_nodes=True` (`Nodes::Implied` in Rust)
     is an option of everything that applies the rule now: `apply_diff`, `merge`, `merge_changes`,
     `rebase`, `amend`, `revert`, `publish` and `transaction`.
     - **Edges and attributes decide, and nodes follow.** An edge that a change adds or keeps brings its
       ends, and a node goes with the last edge that the change takes. No conflict is about a node. That is
       the rule of an update (a node goes with its last triple unless it has attributes), with one
       addition: an attribute holds its node as an edge does, so the node goes with its last attribute,
       too. Otherwise the order of a merge would matter. One side takes the last edge of a node that has an
       attribute, the other side takes the attribute: the first change leaves the node for the sake of the
       attribute, and the second one would leave a node with nothing.
     - **Nodes that stand alone are left alone.** The engine cannot know what they are, and nobody has asked
       for their removal. So one that was there stays, and one that a change adds comes. The price is that
       the two orders of a merge can differ for them: a node that `theirs` has left without edges goes, and
       one in `ours` stays. No version that an import or an update of RDF has made has such nodes. Rejected:
       removing them all (an operation would undo what somebody has just added), and telling the nodes that
       a side has left without edges from those that it has put there alone (one more state of a node, for
       graphs that do not need the option).
     - **An option, not a guess.** A multigraph with IRIs for IDs can hold more than RDF, and a node
       without edges can mean something in it. Rejected: looking whether the graph is RDF (one edge of
       another kind would change what a merge does with all others, and every merge would cost a pass over
       the graph); functions of their own in the RDF module (`publish` and `transaction` replay commits,
       too, and would need twins); a property of the lineage (it would have to be a part of the format and
       of every commit ID).
     - **`merge_changes` takes it, too.** With one base, `apply_diff` finds the nodes by itself. With
       several, each element is decided alone, and a node can come without its edges (in 5 of 958 merges
       of random histories). With the option the change set names the nodes that come and go with
       everything in it that is no conflict, so it equals the difference between `ours` and the merge.
       An edge is not gone as long as one of its attributes is in conflict or was added meanwhile, so
       its ends are not listed either (#623). In a multigraph the parallel edges are the elements: one
       that is in conflict does not hold another one between the same nodes (#687).
     - **An annotation is one element, in whichever form a version has it (#687).** Versions of RDF were
       said to merge as sets of triples, and annotations broke that. The only annotation of a triple is in
       its parallel edge, and several are reifiers in triples. So a second annotation moves the first one,
       and edge by edge that looks like a change of the first one. When one branch had deleted the only
       annotation and another one had added a second, the merge brought the deleted one back, without a
       conflict, and undoing the commit that had written the first one did nothing. Now each annotation of
       a triple without blank nodes comes and goes by itself, and what is left has the form that loading
       gives. The RDF module knows how (`rdf/annotations.rs`): before the engine compares edges, it says
       what becomes of the triples that a change set concerns, where that is not what comparing edges
       would give. So nothing is different in a graph in which no reifier has triples of its own.
       Rejected: keeping all annotations in triples (another format, other commit IDs, and most triples
       have one annotation at most), and a conflict in place of the wrong merge (two changes that have
       nothing to do with each other would have to be resolved by hand).
     - **What is a conflict stays one, unless both changes can count.** Strictly, two first annotations of
       a triple are two elements. But where a version keeps them they are one attribute of one edge, and a
       graph without reifiers must not behave in another way than before. Curators who judge the same
       correspondence differently want to know it, too: the Ontology Studio is about that. So it is a
       conflict if the edge of the triple has three different values in the common version and on the two
       sides, as ever. The exception is a triple that all three have, if a side still has an annotation of
       the common version: then they have changed different ones. The price is that the edge of a triple
       with several annotations does not tell which. If one side deletes such a triple with all that is said
       about it, and the other one adds another annotation, the triple goes and the new annotation stays, as
       a statement about a triple that nobody asserts. Rejected: annotations that are never a conflict
       (the merge would have both judgements, and nobody would know), and one element for the triple with
       all its annotations (a conflict whenever both sides add one).
     - **Several bases, and later merges (#712).** Branches that have merged each other start from what they
       have merged. What a version says about a triple is one thing there: whether it is asserted, and its
       annotations. The edge of the triple follows from that. So its base can be a value that no commit has
       written: one branch annotates a triple, another one asserts it, and only their merges have an
       annotated edge. The first version of the rule looked for the base of the edge by itself, as for every
       attribute, and took it from one of the merged versions. When one side deleted the triple afterwards,
       that was a conflict although the other side had done nothing, and when both changed the annotation,
       it could be none. Now it goes as for every element (101): the commits tell who has changed what is
       said. If only one side has, the other one is out of date, and so it is with each annotation. Where
       both have changed the same, the base is what a merge of the common versions says, or what that merge
       does say if one of the two sides has begun at it. If these versions conflict about the edge, it is a
       conflict in any case. A merge can give an edge a value that no commit has, so it lists these edges as
       it lists nodes. Two branches that merge each other's last version take the same steps for that after
       any number of rounds. Other ways back and forth have the limit of 101, and the error names the
       triple.
     - **Equal annotations have no names.** The rule knows an annotation by what it says. Of two that say
       the same, it knows how many there are, and not which one a side has deleted. For two branches that is
       enough. If three branches add and delete equal ones, how many are left can depend on the order of the
       merges. It is so for every element that branches add, delete and add again. An annotation that says
       something of its own, like its author or time, is not concerned.
     - **A merge knows the nodes that it has decided about.** A merge used to have no change of its own
       (decision 101), and later merges rest on that. Now it can take a node that no commit has removed. It
       keeps a list of these nodes, and later merges take it for a commit that has changed them. So their work
       is the same after 400 rounds as after 40. Commits with attributes take 16 bytes more for that, and 16
       for the list of edges (#687), others nothing. A node with edges needs no base, so a search for it that
       takes too long is no error here. Rejected: a mark that a merge has changed nodes, without saying which
       (every later merge would compare all nodes along the parents, back to that merge).
     - **How a merge was made is found out, not stored.** Repositories do not know the option, and commit
       IDs do not depend on it. Whoever makes a merge again tries the ordinary rule first and then this one.
       If only this one gives the content of the merge, it is made again with it, also when nobody has
       asked for the option: what was no conflict must not become one, and no triple may come or go. That
       holds in the process that made the merge as well, so a loaded history behaves like the one that was
       stored. Rejected: a mark in memory (it would be gone after a load), and replaying such a merge as
       the changes of an ordinary commit (what the new base has undone would come back).
     - **How it is tested.** A model that knows sets of triples only follows random histories through
       every function, both orders, and two writers of a repository before and after a load. A second one
       defines merges by sets of commits, for any graph, also with nodes that stand alone, crossed merges
       and merges with and without the option in one history. The first one agreed on all 238,993 merges
       of 2,000 histories, the second one on all 699,205 merges of 4,000 histories. In 7,554 and 10,163 of
       these, a node goes or stays that the rule for nodes would have kept or taken. Since #687, both
       know annotations as elements: the first one as sets for each triple, also of triples that are not
       asserted, and it compares the digest of every result with that of its triples, loaded. They agreed
       on all 6,815 merges of 60 histories and on all 62,803 merges of 350 histories, 4,345 of these with
       several bases. In 1,415 of the latter, an annotation comes, goes or moves otherwise than edge by
       edge. The full profile runs 400 histories of each. For several bases, the second model had the same
       flaw as the code, and so it agreed (#712). Now it says what these say about a triple as a whole, and
       has histories in which two sides merge the same branches about one triple in different orders, for
       some rounds, and rebase what comes out. It agreed on all 28,830 merges of 160 histories of the old
       kind and all 5,370 with several bases of 270 of the new one. 384 of these start from an edge that
       none of the common versions has, and in 113 the values alone would tell something else than the
       commits.
     - **What it costs (#687).** A merge of versions whose triples have no annotation or one takes as long as
       before (20 ms for 5,000 new triples). It looks at every reifier of the triples that it concerns, so
       5,000 triples with two annotations each take 0.22 s instead of 0.13 s.
113. **CI does everything once, and builds quickly what it only tests (0.5).** Until a push had all of its results took 92
     minutes in `ci.yml` (run 52251546087: 27 jobs with 940 minutes of work, of which GitHub runs twenty at a time), 118
     on macOS once the job had a runner, and 13 for the pages. Most of that had been done before, by another job or in
     another build, or it was the optimization of programs that then ran for a second. The same tests, wheels and mutants
     take a fraction of that now ([the times](../STATUS.md)).
     - **Parts instead of whole profiles.** 17 jobs ran the dist profile, one for each interpreter, and each of them
       built a wheel, the source distribution and all tests of the packed crate again. Now a profile is a list of parts,
       of which `--parts` chooses some, and each is done once per system. A job builds a wheel and tests it on every
       version that would install it. (On Windows two jobs share the four versions of one wheel; a single one was the last
       of all.) What comes out the same everywhere runs on Linux only: audits, campaigns, coverage, mutation controls and
       the tests of the packed crate. The three workflows have twenty jobs together, so none of a push waits for another
       one. A self-test counts them, and finds a part that is missing or done twice.
     - **Wheels are built from the source distribution**, unpacked outside the checkout, which shows that nothing is
       missing in it. Before, it was compiled once more for that.
     - **One build for all mutants.** To compile a mutant took forty seconds, and to run its test half a second. Now a
       function that a mutation changes gets a second body, an environment variable chooses between the two, and
       one build has 293 of the 294 mutants: four minutes, where four jobs took three quarters of an hour each. Every
       mutant still runs alone, and without one every named test has to pass in the same build. The one mutation that is not
       within a function has a build of its own. Eight had to be written in another way for that.
     - **What is only tested is not optimized as if it were shipped.** Link-time optimization treats the library again
       for each of 67 test programs, which was 1,050 of the 1,129 seconds of the tests in release mode. They have a
       profile without it (`release-tests`), which builds in 157 seconds. No test has debug information except for lines,
       which saves half the time and nine tenths of 18 GB.
     - **A wheel is compiled in four parts, and that has a price.** The compiler works on them side by side, but it sees less
       at a time than in one part. A wheel takes 148 seconds instead of 320 on Linux and 181 instead of 408 on Windows.
       The benchmarks take 1.1% longer (geometric mean of 22 cases of the library; 1.7% for 14 others), maximum flows 2 to
       7%. In sixteen parts it would be 1.3%, without link-time optimization 9.6%; two parts were slower than four, and
       hints to inline small functions gave nothing back. The WebAssembly module stays one part, because its size counts.
     - **Tests run side by side.** `scripts/parallel_unittest.py` runs a Python suite in four processes, with the output
       of unittest: 94 seconds instead of 250 on Linux, 73 with a quarter of the random cases. Tests that share a
       preparation stay together. One such class took as long as all other tests, so it is two classes now, and others say
       that their preparation is quick. `scripts/parallel_cargo_test.py` runs four test programs of `cargo test` at a time
       (148 seconds instead of 208 on Linux, 330 instead of 465 on Windows), because cargo waits for the last test of each
       before it starts the next one. Rejected: nextest (as fast on Linux, slower on Windows, where a process for every
       test costs more, and one more tool to install), and all integration tests in one program (it takes longer to build,
       and `--test NAME` would be gone).
     - **Fewer random cases where they are slow, all of them where they are fast.** Without optimization a random history
       takes ten times as long. There a quarter of them run, and all of them in the optimized tests of the same push.
       The first interpreter of every wheel runs all random cases in Python, the others a quarter.
     - **Slow for no reason.** The temporary files of Windows runners were on the slower disk (253 seconds instead of
       649). The unit tests waited for the disk after every commit, which no test can see; those in `tests/` still do,
       because they run the library as it is. Instrumented code counts in memory that all threads share, so coverage
       computes with one thread: one test had taken 293 seconds instead of 7.
     - **Busy machines find races.** Side by side, tests get less of the processor. Five had relied on something to be
       done within 0.1 to 0.3 seconds, and one of these left a thread that kept its process from ending. In another one,
       two processes that collected garbage without a pause outran a push a hundred times, which is where a push gives
       up. Two compared the time of a short run with that of a long one, which such a machine does not slow down alike;
       now they compare eight short runs with it. And one defect was in the library: two writers of refs that exclude each
       other could remove and create the same directories until one of them failed (#715). 180 runs of the Python suite and
       42 of the Rust tests, on machines with more to do than they have processors, showed all but one of them.
     - Rejected: caches of compiled code between runs (not tried: only the dependencies stay the same from push to push, and
       they are cached already); the parallel front end of the compiler (unstable); optimization level 1 for all tests
       (three times as long to build, and the unoptimized ones test the use of the stack); a second job on macOS
       (decision 75: its machines are scarce); leaving anything out for pull requests.
114. **Beside other tools: first what is missing, then the comparison, and that with answers (0.5, #716, #726).** For
     everything in this library there is other software. A reader should see how a job is done with that, what is hard
     about it, and what is gained here. Three steps, in this order:
     - **A survey of some eighty tools** (29 December 2026: documentation, source code, package indexes), which asked in
       both directions. What users of those tools would miss here became issues and is there now: rules for conflicts
       (#717), checks before a branch moves (#718), histories of answers (#719), a backend of NetworkX (#720),
       arrays (#721), RDF/XML (#722), JSON-LD (#723), standing SPARQL queries (#724), and graphs in Git (#725). What stays
       missing is on [the page](alternatives.md#what-others-do-better) with the tools that have it: SQL, data beyond
       memory, clusters, hosted reviews, OWL 2 DL, integer programs, full-text and vector search.
     - **What may be said about others.** Everything that the page says about another tool has a source, or it runs:
       the examples of what goes wrong elsewhere are tests, with the versions in `requirements-alternatives.txt`.
       "We have not found" stands where one would like to write "only". The survey refuted what we would have written
       otherwise: that nobody else merges in the process (DoltLite, Fluree), or merges again after a merge (Git, Dolt,
       DoltLite); that nobody follows removals (NetworKit, Feldera, RDFox, GraphDB) or validates only what has changed
       (RDF4J).
     - **A harness that compares answers** (`scripts/bench_alternatives.py`). A job has one way for each tool, in a
       process of its own, and the run fails if two ways disagree. A way is written as somebody would write it who
       knows the tool. That is work, and it goes wrong in one's own favour: NetworKit's distances came as a Python list
       at first, in 0.5 ms instead of 0.005, and SciPy got a new matrix for each scenario instead of a changed one.
       It also goes wrong the other way: before there were numbers, the page said that others are faster by far on a
       graph that does not change, which is true for NetworKit only. And a number can be nothing at all: one more
       version took 24 KiB in one run and 2.6 in the next, because fifty small ones do not show in the memory of a
       process. Now as many are kept as it takes to see them.
     - **Where it runs.** Every push runs all jobs at a small size (part `alternatives` of the full profile), so the page
       cannot go out of date without a failure. The published numbers are a run at full size on a runner of GitHub,
       because two of the tools have no package for Windows. Such a machine is shared, and the page says to compare the
       columns and not the digits. The summary names the best of the others for each job, also where that is the winner.
     - **Every feature has a place on it.** The first version of the page had fifteen jobs, and left out the integration of
       ontologies, the kernels for graphics cards and the stopping of calls. The guides of the features lead to their
       job on the page, because that is where a reader asks why not to take the tool that they know.
     - **One job to watch.** [Side by side](https://yoichiozaki.github.io/chronograph/demo/beside/) closes every road of a
       town in the reader's browser, by hand and with the library, and both programs are printed below the maps. In
       the smallest town there is no difference, and the page says so.
     - Rejected: a table with ticks for features, which says neither what is hard nor how good anything is; measuring
       servers and products under a licence key, whose documentation is quoted instead; and leaving out the jobs that
       others do better.
115. **Who wins is an argument of the merge, and a removal wins or loses as a whole (0.5, #717).** Every tool with merges has
     an option for "mine" or "theirs". Here `resolve=` is one for everything that brings changes together: `merge`,
     `apply_diff`, `rebase`, `amend`, `revert`, `publish` and `transaction`
     ([semantics](semantics.md#settling-conflicts)). It takes a side, or a function that sees each conflict and may leave
     it.
     - **`theirs` is the change**, whatever the function: the merged version, the change set, the replayed commit, the
       undoing. So `merge(a, b, resolve="ours")` has the content of `merge(b, a, resolve="theirs")`, which a test takes
       for the definition.
     - **A removal is decided as a whole.** A weight has two values to choose from. But if one side has removed a node and
       the other one has linked to it, nothing tells whether an edge went for its own sake or with its node. Either the
       removal stands, with everything at the element, or the element is there as the other side has it. In RDF the
       conflict is about a triple, and the side that wins has said everything about it, annotations included.
     - **The result is a commit like any other.** It is stored as one whose content does not follow from its parents, so
       a rebase, a load or another merge does not ask again, and nobody needs the rule to read it. How somebody has come to
       a content does not count anywhere, only which merge of the two versions gives the same. So a version in memory and
       the one that a repository loads take part in later merges in the same way.
     - **A merge that is made again has its decisions with it (#730 to #732, #743, #745).** At first a settled merge was
       replayed like a commit with changes of its own. So a rebase brought back what others had taken back, forgot that
       nodes were implied, and asked again. Then the answers were searched: which ones give the content of the merge? A
       review found eleven kinds of histories in which the search failed, for example after 17 other merges, or if a
       commit had undone another one. Now nobody needs the answers (`decided.rs`). What the merge has made of its first
       version, what its conflicts were about, and what it has left alone where a change of the other side comes now: all
       of that holds wherever both sides have what they had. That is one rule for values, nodes and edges, and for what is
       said about a triple. This is one value if it was in conflict, and otherwise each annotation is one.
     - **Random histories need rules that hold whatever has happened.** The first test compared such a merge with its
       definition, value by value, and it excused what followed a question. A third review then found eight more kinds of
       histories: two merges in a row, or a value that the other side had passed on the way. So now three lines of
       commits merge each other with any decisions, and four things must be true of every rebase. Beside something
       unrelated all comes out as it was, and nobody is asked. An answer stands. What nobody has known does not go
       without a question. What the caller has decided against does not come back. Runs with 80 million such histories,
       on the machines of the CI, found twelve more mistakes, most of them one in a million. (The last two: an answer decides
       whether something is there. What it has is then the same as without a question, but for the value that the answer was
       about, #772.) After that, the older models
       of merges (decision 101) ran with 100,000 histories instead of some hundred, with annotated triples and with merges
       that something else has made. They found six more.
     - Rejected: storing the decisions in the commit. Its ID would depend on how somebody has come to a content, and
       merges that other tools have made would have none.
     - Rejected: a version with conflicts in it, which Dolt keeps in tables. No index could move to it, and every reader
       would have to know. And markers in the values, for the same reason.
     - A model of the definition on plain maps, with every kind of graph, agrees on 3,000 random pairs of branches, on
       1,500 pairs that have merged each other before (#728, #744), on 400 histories that go on after such a merge, and on
       1,000 whose merges with random decisions are made again elsewhere (each for eight kinds of graphs).
116. **Checks are functions of the caller, and a history of answers is one query that walks (0.5, #718, #719).**
     - **`check=`** of `publish` and `transaction` sees the version that is to become the tip, and again after each
       replay on what others have published. The ref moves by compare-and-swap from the version that was checked, so what
       passes is what is there. The function runs where the change is made. A repository holds data and no programs, so
       one that is served to others does not check what they push. Rejected: hooks that are stored in a repository, which
       would run code from whoever can write to it.
     - **`query_history`** answers "since when?" for a query in Cypher or SPARQL
       ([semantics](standing-queries.md#what-a-query-has-returned-query_history)). By definition it is the query on every
       version. It keeps one standing query and moves it forward through the versions. These are rebuilt backwards from
       the newest one, in stretches of the square root of their number, so that about twice as many are in memory and
       not all. A history of 5,000 versions costs what its changes cost. The result has versions and times, and a row that
       comes back has two spans.
     - Rejected: evaluating the query at the times where a fact has changed, which needs an analysis of the query for every
       language and is the same as the above for a join; and intervals of validity in the storage, which every version
       would pay for.
117. **Code for NetworkX runs on Chronograph, with the results of NetworkX (0.5, #720).** Whoever has code for
     NetworkX had to convert graphs, rename functions and accept other ties to use the library. Now the package is a
     backend of NetworkX: 247 functions of NetworkX 3.7 (242 of 3.6.1) run natively in code that does not change
     ([page](networkx.md)), and a version is a graph for all of them.
     - **The same result includes the order.** The library goes through nodes and neighbors by ID, so that a result
       does not depend on how a graph came about. In NetworkX it does: a node lists its neighbors in the order in
       which their edges came, and that decides which of two shortest paths, which component first, which topological
       order. Naming the nodes by their places with zeros in front keeps the order of the nodes, but not that of the
       neighbors. So there are two ways. What does not depend on the order of neighbors runs in
       `chronograph.algorithms`, on a version that is made of the converted lists. Everything else runs in a new
       module of the core, `algorithms::ordered`, which takes neighbor lists as they are and makes the choices of
       NetworkX. It also takes costs that are signed, floats or both, without rounding a whole number.
     - **What is not equal is not offered.** Of 311 functions of the library with a namesake in NetworkX, 196 are
       offered. The others draw random numbers, choose by the order of a set, approximate, or make a graph, which
       takes most of the time whoever does it. The page names every one with its reason, and a test compares the page
       with what is registered. (The other 51 functions that are offered have no namesake in the library.)
     - **Refused with a reason, never bent.** NetworkX asks before a call whether the backend can take its arguments.
       The backend says no, and why, for weights that are neither `int` nor `float`, for whole numbers that a float
       would round where NetworkX calculates with floats, for classes of graphs with an adjacency of their own, and
       for graphs in which an edge has other attributes at its two ends. Then NetworkX runs the call itself or raises.
     - **A version needs no wrapper.** The dispatcher of NetworkX asks an argument for `__networkx_backend__`,
       `is_directed()` and `is_multigraph()`, and `Snapshot` has them now. The library keeps the adjacency of a
       version in dense rows for all of its functions, and these are read where they are. For a function that the
       backend lacks, NetworkX gets a graph that is kept with the Python object of the version, where the garbage
       collector sees it. Functions change their argument for a moment, and what they return can share parts with it,
       so this graph is compared with the version before it is used again.
     - **No stale answer.** NetworkX keeps a conversion with the graph and drops it at every change that it knows of.
       Four cases needed care. Views do not learn that their graph has changed, so they are converted at every call.
       `remove_node_attributes` and `remove_edge_attributes` of NetworkX 3.6 do not tell anybody; the backend makes
       them. A conversion that was interrupted counts as impossible from then on; the backend forgets that. And copies
       and pickles of a graph would take the conversion with them; it turns into nothing there.
     - **`import networkx` stays light.** NetworkX calls the function behind `networkx.backend_info` at every import,
       and to import anything from `chronograph` loads the native module. So the description is a package of its own,
       `_chronograph_networkx`, in the same wheel, which imports nothing. An import of NetworkX takes 89.8 ms with it
       and 87.9 ms without (medians of 41 in turn); the package alone takes 0.2 ms.
     - **`should_run` says no where a conversion does not pay.** NetworkX asks when it has the choice
       (`backend_priority`). Every function was timed with graphs of 25, 250 and 2,500 nodes. One that needs more than
       five calls to make up for the conversion stands in a list: 19 that NetworkX does sooner than any call of a
       backend, 18 that are worth it only if the graph is converted already, 43 searches that are worth it from 250
       nodes on, and 5 that NumPy and SciPy do sooner. The first list went by judgment, and had 13.
     - **Tests.** Every offered function is called with and without the backend for random graphs of every kind, as a
       graph and as a version, with wrong arguments, too. Longer comparisons, with up to 6,000 graphs for each
       function, found what the 120 of the tests had missed: ties that the rounding of floats decides (the votes of
       `voterank`, simple paths of the same length), and weights that are all 0 or add up to 0. Tests without NumPy
       found two functions for which NetworkX has two methods with different results, of which it takes one if SciPy
       is installed. These are repaired or left to NetworkX, and have tests. Since then the backend agrees in 5.9
       million calls with NetworkX 3.7 and in 1.9 million with 3.6.1, all of them (same run as below). NetworkX's own
       tests run with the backend: 9,127 pass, 60 are skipped and 741 fail as NetworkX expects. Without the backend it
       is the same but for two tests, which have to fail and stand in a file with the reason. If NetworkX may not take
       the place of the backend, 5,291 of these tests end early, because they call a function that the backend lacks
       or with arguments that it refuses. That says nothing more and takes longer, so CI does not do it
       (`--only-native` lists what is missed).
     - **What it gives.** With 100,000 edges, NetworkX, the first call and the next one take: `connected_components`
       23.7 ms, 23.1 ms, 1.55 ms; `pagerank` 130 ms, 49.3 ms, 4.75 ms; `clustering` 424 ms, 51.8 ms, 10.1 ms;
       `betweenness_centrality` with 100 sources 10.5 s, 124 ms, 99.2 ms ([run
       52431062777](https://github.com/yoichiozaki/chronograph/actions/runs/52431062777): Intel(R) Xeon(R) 6975P-C, 4
       threads; `scripts/bench_networkx.py`).
     - Rejected: a wrapper around a version (one more class to know, and `Snapshot` can do it); only the library with
       padded IDs (other paths, trees and orders than NetworkX); the results of the library where NetworkX's differ by
       a tie (nobody could switch the backend on for a whole program); a copy of Python's random numbers for the
       functions with a seed (they would have to draw in the same order as NetworkX's loops for ever); graphs of
       NetworkX as results, except for trees and the like (to build them takes longer than to compute them); settings
       of our own.
118. **Arrays are copied out of the view that the library runs on (0.5, #721).** `to_csr` gives a version to SciPy, igraph,
     rustworkx, NetworKit and whatever else computes on arrays ([recipes](recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit)).
     - **Plain memory, no dependency.** The arrays are read-only `memoryview` objects, which NumPy reads in place. NumPy and
       SciPy stay optional: only `to_scipy` imports them. The numbers of the nodes are the order of their IDs, so they do not
       depend on the history, and `nodes` leads back.
     - **Copies instead of views** of the memory of the core. A view would have to keep the version alive through the
       buffers of another library and show memory that must never be written. A copy of 120,000 edges takes less than a
       millisecond, and the algorithm that follows takes more.
     - **`int32` for the columns**, because SciPy converts anything else to it first. Weights are `uint64`, exact, or
       `float64` for an attribute. A multigraph gives one entry per pair, with the smallest weight, as the algorithms of the
       library read it.
     - Rejected: a function for each library. They change, and each takes the arrays with a line or two. The recipes run as
       tests against the real ones.
119. **RDF/XML read and written natively without an XML crate (0.5, #722).** Most published
     ontologies (`.owl`, `.rdf` in OBO, OAEI and W3C vocabularies) are RDF/XML. Rejecting them
     sent callers to `rdflib`, which is slow and unavailable in WebAssembly.
     - **A small XML 1.0 + Namespaces 1.0 parser in `rdf/xml.rs`.** `chronograph-core` stays
       dependency-free (`#![forbid(unsafe_code)]`, MSRV 1.88). The parser decodes UTF-8 and UTF-16
       with a byte order mark, handles the XML declaration, comments, processing instructions,
       CDATA, character and predefined entities, and general `<!ENTITY>` declarations of an
       internal DTD subset (used throughout `.owl` files for namespace prefixes) while never
       loading external resources. Namespace bindings use a hash map with an undo log (`O(1)`
       lookup and scope exit, linear on thousands of `xmlns:*` attributes), element nesting is
       iterative (`MAX_XML_DEPTH = 256`), and entity expansion enforces a depth cap (`16`), a
       per-entity cap (`64 KiB`) and a document-proportional total budget (`max(1 MiB, 16 × input
       bytes)`), stopping exponential and quadratic blowups in linear time while letting large OBO
       ontologies expand millions of short `&obo;` references. `rdf:parseType="Literal"` applies
       Exclusive XML Canonicalization with an undo stack for visibly utilized namespaces.
     - **RDF 1.1 Recommendation plus RDF 1.2 Working Draft (`rdf/rdfxml.rs`).** Implements the
       entire RDF 1.1 XML Syntax grammar and the RDF 1.2 XML Syntax Working Draft (10 December
       2026): `rdf:version` (`"1.1"`, `"1.2-basic"`, `"1.2"`), `its:dir` (honoured when
       `rdf:version` is `"1.2"` or `"1.2-basic"`), `rdf:parseType="Triple"` (honoured when
       `rdf:version` is `"1.2"`, ignored in `"1.1"` as the W3C test suite requires), and
       `rdf:annotation` / `rdf:annotationNodeID`. Generated blank node labels avoid `g<n>` tokens
       in both the document and DTD entity values.
     - **Readable, deterministic writer.** Groups triples by subject, uses the first unannotated
       `rdf:type` class IRI as the typed node element name where XML allows it, declares only used
       prefixes, writes single-use blank nodes inline (bounded to 32 levels, breaking cycles
       deterministically) and resource-only lists with `rdf:parseType="Collection"` (RDF/XML
       collections take node elements only, so lists with literals stay ordinary `rdf:first` /
       `rdf:rest` descriptions), and emits `rdf:version="1.2"` / `its:version="2.0"` only when RDF
       1.2 constructs occur. Named graphs, predicates without a trailing XML `NCName` or equal to
       reserved `rdf:` syntax names, and characters forbidden by XML 1.0 fail upfront with
       `InvalidArgument` before anything is written.
     - **Rejected.** Pulling in `quick-xml` or `roxmltree` (breaks the zero-dependency rule of
       `chronograph-core`); building a DOM before emitting triples (doubles peak memory on large
       `.owl` files); a fixed small byte cap on total entity expansion (breaks real OBO ontologies
       that expand short namespace entities millions of times); delegating RDF/XML in Python to
       `rdflib` (absent in Rust and WebAssembly, and an order of magnitude slower).
     - **Measured** (lab run 52398442661 on Ubuntu x86_64, CPython 3.13.18, `pyoxigraph` 0.5.14,
       `rdflib` 7.6.0):
       - **Conformance and public ontologies.** All 197 W3C RDF/XML tests (`rdf/rdf11/rdf-xml`:
         126 evaluation and 40 negative syntax; `rdf/rdf12/rdf-xml`: 29 evaluation and 2 negative
         syntax) pass with 0 exclusions, bringing the vendored W3C RDF suite to 1,430 passing
         tests and 930 round-tripped inputs; 5 new mutation controls are caught. Ten
         public ontologies up to 35,354 triples (`w3c/owl.rdf` 450, OAEI Anatomy `mouse.owl`
         15,958 and `human.owl` 35,354 with internal DTD `<!ENTITY>` subsets, and the 7 OAEI
         Conference `.owl` ontologies) give identical RDFC-1.0 digests in Chronograph,
         `pyoxigraph` and `rdflib`; OBO's `hp-base.owl` (48.55 MB, 572,814 distinct triples) gives
         the same number of triples in all three, and again after it was written and read. (Its deep
         trees of blank nodes were not compared by digest.)
       - **Throughput.** In `chronograph-bench rdf` (200,000 entities, 1,090,000 triples, 73.78 MB
         of RDF/XML, median of 5 runs), `parse_dataset` took 1.92 s (38.5 MB/s, 569k triples/s),
         `parse` into a versioned multigraph snapshot 2.43 s (30.4 MB/s, 449k triples/s, equal
         digest to N-Triples and Turtle), and `serialize` 1.44 s (51.5 MB/s, 755k triples/s). On
         `hp-base.owl` (48.55 MB, 572,814 triples), Chronograph parsed quads in 1.78 s (27.3 MB/s)
         and built a snapshot in 1.89 s (25.7 MB/s), against 0.61 s (79.1 MB/s) for `pyoxigraph`
         quad streaming (`Store.bulk_load` 1.11 s, 43.6 MB/s) and 14.31 s (3.39 MB/s) for `rdflib`
         (7.6× slower than Chronograph's full snapshot build, and 14.6–16.8× slower on OAEI
         Anatomy `mouse.owl` and `human.owl` at 49.0 and 46.8 MB/s vs 3.36 and 2.87 MB/s). On a
         generated 265,000-triple RDF 1.1 document (17.74 MB), Chronograph read a snapshot at
         35.1 MB/s (0.505 s) and serialized at 63.0 MB/s (0.282 s), against 67.2 MB/s (0.264 s) /
         310 MB/s (0.057 s) for `pyoxigraph` and 2.72 MB/s (6.52 s) / 9.81 MB/s (1.81 s) for
         `rdflib`.
120. **JSON-LD is another spelling of the dataset, and a URL is a key, not a request (0.5, #723).**
     One release of a vocabulary should give the same snapshot tomorrow, even if a context changes
     or its site goes away. The caller supplies the contexts by absolute URL. A remote document's
     URL resolves references in that document, not ordinary identifiers in the data. `@import`
     and property- and type-scoped contexts have no other loader.
     - **Read the whole document.** A context or type at the end can change the first property.
       The WebAssembly protocol's JSON reader already distinguishes integer and floating inputs,
       but converts them to `i128` and `f64`. Here a number keeps its token until expansion decides:
       `9007199254740993` is an exact integer, `1e21` an `xsd:double` and `@json` uses binary64
       and UTF-16 key order (RFC 8785). Duplicate keys are errors. The core still has no dependencies.
     - **Do not build the flattened graph twice.** Descriptions of the same node in one graph
       contribute to the same set of quads; only `@index` needs a conflict check. The usual
       dataset import then labels blank nodes, compares releases or appends with fresh blanks.
       Context tables are shared until changed. A count of protected terms makes clearing
       the context independent of the table size. Expansion, scoped and remote contexts and
       term dependencies share 32 recursion steps. Separate limits overflowed a 1 MiB stack
       together in a Windows debug build. A separate budget charges repeated context visits,
       table copies, expanded names and emitted quads. A small
       graph of references could otherwise expand exponentially even without a cycle.
     - **Write expanded form.** No choice of terms or remote context can change the meaning of
       the output. Walk backwards from `rdf:nil`, inlining only unshared cells in the same graph.
       Keep cycles and deep nesting explicit. An optional `rdf:type rdf:List` is absorbed by
       the standard list conversion unless `use_rdf_type` is set. Native values are opt-in:
       `1.0E0` can come back as an integer. Rejected: a network loader, another runtime package,
       framing and compaction for an RDF interchange API, or guessing a JSON-LD spelling of
       RDF 1.2 triple terms and directional strings. JSON-LD 1.1 has two experimental direction
       mappings, both available explicitly.
     - **Checks.** All 502 applicable W3C tests, 95 of them exact error codes, against the
       published N-Quads by isomorphism or the published expanded documents by JSON-LD object
       comparison. The 20 exclusions require 1.0. rdflib reads generated graphs and what we
       write, and we read its output. Its writer needs an entry into a blank node cycle.
     - **Beside two readers.** Lab run 52387566846, job `interop.sh`, at `e8025c88`, Linux x86-64
       on an Intel Xeon Platinum 8573C, CPython 3.13.18, release wheels. Four schema.org examples (Person,
       LocalBusiness, Painting, Restaurant), the W3C VC 2.0 university degree example 4 with
       its published contexts and the schema.org 30.1 current HTTPS vocabulary: 48, 8 and
       17,515 triples. The three readers agreed by canonical N-Quads, as did their outputs
       read by another reader. Contexts by URL were also checked against inline contexts.
       The signed VC example 11 has 14 quads, five in a graph for the proof. PyOxigraph
       agrees on the whole dataset. rdflib agrees on the union of the graphs but puts the
       proof triples in the default graph unless the graph is named explicitly, as it is
       in our expanded output. These are data comparisons, not signature checks.
       The timed readers had identical in-memory documents with contexts inserted, without
       fetching anything. They produced a Python list of quads (`parse_dataset`), a list of
       PyOxigraph quads or an rdflib graph. The writers started at a snapshot, quads or a graph.
       Median decimal MB/s of input or output across five processes, one warm-up and 1–40
       timed calls per cell and process. In document order, read / write:
       Chronograph 20.37 / 52.52, 38.63 / 51.15, 22.78 / 51.16;
       PyOxigraph 0.5.14 22.94 / 129.24, 16.69 / 141.41, 35.25 / 175.06;
       rdflib 7.6.0 11.47 / 7.09, 9.91 / 7.19, 5.02 / 8.04.
       Context bytes dominate the first two inputs. Output sizes differ: for the vocabulary
       1.77, 1.93 and 2.35 MB respectively. PyOxigraph wrote faster in all three and read
       faster in two.
121. **SPARQL keeps ordered occurrences and the scans that led to them (0.5, #724).**
     A [standing SELECT or ASK](sparql.md#standing-queries) follows a snapshot to any descendant.
     Its result has the exact order of `sparql.query`. `changes` and `timeline` give multiset
     differences of the pages; true is one empty row and false none.
     - **Every occurrence has a position.** The position consists of the choices of the cursor
       of decision 95: triple, graph, branch, pair, position in a table, sort key before the
       earlier position. DISTINCT and groups keep their first position. A change can move an
       unchanged row, even without ORDER BY: the planner of decision 70 may now start at another
       predicate. So a pattern watches the counts and degrees on which its plan depends. An
       input with a different plan opens again. At a page cut only a band as wide as the change
       can enter or leave. Rejected: a canonical order of our own, which changes LIMIT, SAMPLE,
       GROUP_CONCAT and the rounding of a sum.
     - **The input to an update is the change in the parallel-edge records.** Weights are
       invisible, annotations are the triples of their reifiers. In a merge of FROM graphs
       a triple goes with its last copy. Persistent B+ trees arrange only the predicates and
       combinations of bound positions that a scan can need. They store node IDs, not the term
       numbers of one evaluation: a calculated string can become a node in a later version.
       Nothing the query makes goes into the lineage.
     - **Lost prefixes take their extensions with them.** New ones read the new data; only
       prefixes that stay see individual changes. The other joins lose the pairs of lost left
       rows first, apply the changes on the right to the survivors, and add new left rows last.
       Each pair is counted once. OPTIONAL counts pairs that pass its condition; MINUS needs
       a shared bound variable. The ordinary evaluator runs correlated EXISTS, recording even
       the scans that found nothing. An input whose reads did not change must make the same
       decisions in the same order. Rejected: an ordinary semijoin for EXISTS, because it
       substitutes even in subqueries and changes what MINUS considers a shared variable.
     - **Counts and group members.** Non-distinct COUNT of rows and variables uses the size and
       bound counts. Other aggregates revisit only the affected groups in cursor order, with
       the ordinary evaluator. The update keeps the feed between parent and child, not a strong
       reference to its parent.
     - **The cursor decides errors.** A complete intermediate result may be too large or read a
       bad record after the point at which ASK or LIMIT stopped. In that case the cursor gives
       the answer or the error. Neither is guessed. The same goes for stateful functions, paths
       with repetition, an optional step or a negated set, merges that need new labels, and
       exceptionally large plans. A specific regression: VALUES before a missing predicate in
       a named graph can still exceed max_solutions. The conservative policy rebuilds on the
       first removal; dynamic follows net changes. Both have the budget of the last full
       evaluation, at least 4,096 units, checked also within a scan of EXISTS.
     - **Measurements** ([full table](performance.md#standing-sparql-05), lab run
       [52389265354](https://github.com/yoichiozaki/chronograph/actions/runs/52389265354)).
       Linux release, five repetitions after a warm-up, alternating dynamic `at` and a warm
       `query` on the same target. One deletion, or 10 or 1,000 changes half of them deletions.
       Answer materialization and verification were separate. For a selective chain, triangle,
       group, filtered OPTIONAL and NOT EXISTS, one deletion took 9, 26, 17, 8 and 9 work
       units both at 100,000 triples and at a million. At a million, medians in ms for one
       edit (`at` / `query`) were 0.031 / 0.224, 0.101 / 74.483, 0.078 / 62.953,
       0.179 / 254.423 and 0.036 / 87.436. For 10 edits `at` took 0.177–0.796 ms and
       for 1,000 edits 24.751–71.579 ms. The extra live heap with both snapshots and the
       parent index retained was 22.4–61.1 KiB, 198.0–359.4 KiB and 11.6–20.2 MiB,
       respectively. The base indexes took 219.9–632.7 MiB.
     - **Losses.** At 100,000 triples, 1,000 edits lost to `query` in all five cases.
       Reading all rows after one edit of the million-triple OPTIONAL took 114 ms. A single
       deletion that removes 200,000 solutions took 90 ms against 0.104 ms fresh, because the
       fresh answer is empty. Dropping whole trees when a relation empties avoids individual
       removals (780 ms in the earlier run 52385243600), but the feed still has all those rows.
122. **Git gets statements, and people keep their files (0.5, #725).** Most ontologies live in Git. `python -m chronograph`
     has a diff, a merge and a text for [graphs in files](git.md), and Git runs them.
     - **What a merge is.** The three-way merge of RDF versions (decision 112), with one more rule: triples never conflict, so
       a value that both sides have replaced by different ones would be there twice. That is reported, because a person
       has to decide it. The file has the value of the current branch then, and a comment that says so.
     - **What the file looks like** matters as much as what it says. The text is the first of these that says what the merge
       says, compared by canonical form: that of a side; that of a merge of lines by Git; that of a merge of statements, each
       with its comments; and only then one that is written anew. So nothing is reformatted that nobody has touched, and
       whatever a cheap way gets wrong is not taken.
     - **What cannot be read is left to Git**, with its merge of lines and its markers. A driver that fails must not leave a
       file in a state that nobody expects.
     - Rejected: a parser that keeps the layout of every statement, which would be a second grammar beside that of the
       core; canonical files, which put every statement in order and lose what people write between them; and a merge driver
       for JSON-LD in the recommended configuration, because a document that is written anew loses its context.
     - The tests read the configuration from the page and run a repository of Git with it.
123. **In SPARQL, equal values are equal and an error is a value (0.5, #750).** Three answers were wrong. A filter in a
     group inside an `OPTIONAL` became the condition of the `OPTIONAL`, because groups inside groups were simplified
     while they were translated. The standard simplifies at the end (section 18.2.2.8). So a group hands over only the
     filters that stand in it, and a filter further inside does not see the solutions before the `OPTIONAL`. `ORDER BY`
     compared the datatype and the text of equal numbers, to have a total order, so a second condition was never asked.
     Now values decide. What is equal under every condition stays in the order of the solutions, which is the same for
     the same content anyway; only `query_history`, which compares the orders of many versions, goes on with the node
     IDs. `MIN` and `GROUP_CONCAT` left out what is unbound, as rdflib does. In section 18.5.1 an error stays in the
     list, and it is the lowest value of all, so neither has a value then, as in Oxigraph. Rejected: an option for the
     old behavior, since a subquery inside the `OPTIONAL` says the same in every engine.
     - **A string with a language is different from every other literal.** The comparison with a literal of an unknown
       datatype was an error, as the text of the standard has it for two literals that are not the same term. The tests
       of SPARQL 1.0 expect more ("language tag awareness"), an extension may turn an error into a result (section
       17.3.1), and Oxigraph does so, too.
     - **The tests of SPARQL 1.0 are vendored.** They are older, and 484 more. One of them would have shown the first
       mistake; the other two needed tests of their own. The harness finds a manifest by its list of tests now, not by
       its name, and a manifest without tests is an error: two directories name theirs by a blank node and would have
       been skipped without a word.
124. **Escapes of SPARQL stand in IRIs and strings only (0.5, #751).** SPARQL 1.1 (section 19.2) replaces `\u0041` anywhere in
     the text before it reads anything else. The tests of SPARQL 1.2 want an error in two of these cases, and both would
     pass as queries if we followed 1.1. We read 1.2 as well, with one parser for both, so its rule holds. It is also the
     safer one: an escaped quotation mark cannot end a string. Turtle has the same rule. Rejected: a parser that asks for the
     version first, for a spelling that we have not seen anybody use.
125. **Where RDFC-1.0 leaves a choice, the content decides (0.5, #753).** The standard tries every order of blank nodes that
     look the same and keeps the first of the smallest result. Two orders can have the same result by its rules and still
     label different nodes, and which one came first depended on the labels in the file. So isomorphic data could have two
     digests. Of such orders we take the one whose list of numbered quads is the smallest. Nothing changes where the standard
     decides, and its tests pass as before. In the other cases, which need blank nodes that are symmetric in one respect and
     not in another, another program may choose differently; the standard does not say which of them is right. Rejected: to
     leave it, because a digest that depends on labels is what canonical forms are there to avoid.
126. **`AND` and `OR` stop when the result is certain (0.5, #787).** `WHERE n.y <> 0 AND n.x / n.y > 1` is how everybody guards a
     division, and Neo4j documents that it works. To check both operands of every row, which would find more mistakes, broke
     it. What can be found without a row is found before the statement runs: a number, a text, a list or a map that is written
     as an operand of a logical operator is an error, also where no row would have come that far. An operand from the data is
     checked when it is needed.
127. **Two naive interpreters judge the query languages (0.5).** The W3C tests and the TCK have one question for each rule. The
     mistakes that reviewers found (#750, #752, #787) needed two rules at once. So `tests/python/_sparql_model.py` and
     `_cypher_model.py` evaluate queries as the text of the standard, or of our own guide, says it, with nested loops, and random
     queries on random data must have the same answers. They know nothing of the engine, not even its parser: the generator
     makes a tree, and writes the text from it. Before they came into the repository they had agreed in 146,000 cases of
     SPARQL and 114,000 of Cypher: a query on a graph, or on every version of a history. CI runs a few thousand;
     `CHRONOGRAPH_PROPTEST_SEED` and `CHRONOGRAPH_PROPTEST_CASES` make it another sample, or a larger one. Rejected: a comparison with another engine alone, because each of them has rules of its
     own exactly where the questions are difficult.
128. **Small rules from the second check (0.5, #807 to #814, #823, #824).** The same models have read the library again, each
     a part that another one had read before. Where a choice was open, we took these ways:
     - **`GROUP_CONCAT` takes strings only.** The standard defines it by `CONCAT`, in 1.1 (section 18.5.1.7) and in the draft of
       1.2, and `CONCAT` takes string literals. Jena, RDF4J and rdflib convert numbers and IRIs, Oxigraph does not. We follow
       the text, as for unbound values (decision 123), and the guide says how to convert.
     - **A year beyond 64 bits is a limit of ours**, not a mistake of the document. So the literal is well-formed, SHACL has
       nothing against it, and only what needs its value fails.
     - **An update or append closes gaps in the numbers of equal blank nodes, a merge does not.** Labels follow from the content,
       but a merge that renamed nodes would touch what nobody has changed, and the next merge could not tell. So the first
       writer that has to do with such a blank node puts it right, and pays for no other.
     - **Default attributes of RDF/XML count against the limit for entities**: a short document cannot stand for a very long one,
       whichever of the two ways it takes.
     - **NaNs are after all numbers in Datalog**, as the documentation of `Term` says, not where the bits would put them.
129. **Several agents, one run of the CI (0.5).** A run of the CI takes twenty jobs and one to two hours, and there are as many
     runners. The corrections of agents come in ten or twenty at a time, so a run for each would take days. Now an agent works on
     an issue of its own with the branch of the next batch as its base. Pull requests into such a branch start no CI. Somebody
     reads each of them, corrects it if needed, merges it into the branch and runs the tests of what it touches. The batch
     goes to `main` in one pull request with all required checks. What it costs: if a check fails, one has to find out which
     of the changes it was. So far the message of the failing test said so. Rejected: fewer checks for small changes, because
     several of the small ones had broken something far away.
130. **What people miss first (0.5, #831 to #834, #839 to #841, #843, #854).** After looking for mistakes, the same models wrote down what
     somebody misses who comes from another tool. Where a choice was open, we took these ways:
     - **Cypher does what the TCK says, and rounds once.** `^` always gives a float and goes from the left (`2 ^ 3 ^ 2` is `64.0`), and a
       sign binds tighter (`-3 ^ 2` is `9.0`). `stDev` and `stDevP` are computed exactly and rounded at the end, as `avg` is, so they do
       not depend on the order of the rows. The trigonometric functions and `^` are made of basic operations in
       `algorithms::portable`, because an answer has to have the same bits on Windows, Linux, macOS and in a browser. (The `pow` of
       MinGW is wrong by up to a hundred units in the last place.)
     - **`max_rows` counts what each step gives**, not the sum of all, and only rows that somebody needed: a query that stops early
       because of its `LIMIT` does not fail for what it never looked for. That is what `max_solutions` means in SPARQL.
     - **The parameters of an update stand everywhere**, also in `INSERT DATA`, where the standard allows no variables. There they are
       not variables but values, and the text without them is refused as before. Otherwise everybody would write texts by hand, with
       the quotation marks of others in them.
     - **`YEAR` and its neighbors answer for a date.** The standard knows them for `xsd:dateTime` only and wants an error for `xsd:date`.
       rdflib and Oxigraph answer as we do now, and nobody can want the error.
     - **Readers stay silent about what they leave out, unless they are asked.** JSON-LD and RDF/XML define that a name without a
       meaning gives no triple, so it is no mistake of the document. `dropped=` gives a report of the first hundred and the number of
       all, or an error. The command line, which people read, always says it.
     - **A weight takes what has `__index__`**, as sizes and seeds do. `True` and `3.0` stay errors, because each of them is more often a
       mistake than a weight.
     - **A page that computes for long has its engine in a worker**, and to stop a call means to end the worker. The next one gets the
       same versions by the requests that made them. A snapshot file would not do: it has no history, so merges, differences and names
       of versions would be others.
131. **What people miss first, second part (0.5, #842, #858 to #861, #863, #870, #889).**
     - **`SERVICE` and `LOAD` call a function of the caller.** Chronograph opens no connection, so that the text of a query can never
       make a server ask another one. The function gets the query for the service with the values that are bound already as `VALUES`,
       for a hundred solutions at a time: one request for each solution would be slow, and one for all could be too long.
     - **A standing query with `max_rows` counts every row of a step**, also those that a fresh query does not reach because a `LIMIT`
       stops it. As long as none is beyond the limit, no fresh query can fail, and the result is maintained; otherwise a fresh query
       decides. How many rows a fresh query sees depends on the order in which it searches, and an update does not know that order.
     - **What checks a flow shares nothing with what finds it**, and it looks at the flow before the certificate. So the error tells
       "no longer possible" from "no longer proved to be the best".
     - **Budgets count steps and not time**: pivots (`max_pivots`) and moves (`max_moves`). Their number is the same on every machine.
     - **`limit` gives the first answers in the order of the IDs.** The search for all cliques begins with a pivot and does not find
       them in that order. With a limit it goes through the nodes in their order and leaves out a branch only if a node that was
       excluded is adjacent to all that is left. In the worst case that takes longer than the search for all, but not usually: with
       100 nodes and 98 percent of the edges, the first thousand cliques took 0.06 seconds, and all of them more than 30.
     - **A path is a map of IDs, and shortest paths come before `WHERE`.** Results have nodes as IDs and relationships as pairs of IDs,
       and paths follow that. Of several shortest paths, `shortestPath` takes the first by ID. To search on for a longer path that
       satisfies any condition can take exponential time; `WHERE` with a pattern of variable length does that for whoever wants it.
     - **Compact JSON-LD is read again before it is returned.** A context can give a name another meaning than the writer chose it for.
       So the writer compares what a reader gets with what it had, and where these differ, it writes the nodes in full below the
       context. That costs the time of reading once more, and nothing is lost, whatever the context is.
     - **A rooted branching may leave nodes out, a rooted arborescence may not** (`NotConnectedError`), as their names say.
     - **Where an order counts, a mapping, a set and a text are errors.** Python goes through all of them, and so
       `linear_program({0: 3, 1: 2}, ...)` optimized the keys. A generator is still fine, since whoever writes one gives it an order.
132. **What the third look at the whole library corrected (0.5, #888, #897 to #899).**
     - **A call asks for signals once more directly before a change**, however short it was, because a `KeyboardInterrupt` that comes out
       of a call has to mean that nothing has changed. What is left is the moment of the change itself: microseconds as a rule, and some
       milliseconds with tens of thousands of new names. To take a change back afterwards would not do, since another thread may have
       seen it.
     - **SHACL: shapes that need entailments are refused where there are none.** The Recommendation wants a failure if a processor does
       not support the regime that `sh:entailment` names (section 1.5). A reasoner has the entailments of RDFS under both of its
       profiles. It is refused for the regimes of OWL, because OWL 2 RL is a part of them only.
     - **SHACL: a class is a target if it is declared as a shape.** Section 2.1.3.3 asks for the type `sh:NodeShape` or `sh:PropertyShape`.
       pySHACL takes every shape that is a class. We follow the text: who gives a class a constraint without the type gets no target,
       and the guide says so.
     - **Limits count while facts are collected.** An update can collect more changes than it keeps, because some cancel each other. If
       these alone are more than the limit, it starts afresh, and the fresh evaluation decides whether the limit is passed.
133. **What people miss first, third part (0.5, #849 to #852, #855, #856, #862, #864, #887, #890, #905, #909).**
     - **A plan comes from the code that runs the query.** `explain` calls the function that chooses the lookups, and the counts are noted
       by the matcher and the operators themselves, so it cannot say anything else than what happens. The names and types of its fields
       are public API. Its text and the steps that a query has are not, because better choices must stay possible. An index that the
       choice needs is built for the plan and dropped, so asking about a query does not make the next one faster.
     - **Git merges prefer the merge of lines to the text of one side.** This changes decision 122: the text of a side can say what the
       merge says and lack a comment that the other side has written. So the merge of lines and that of statements come first.
     - **An index of a maximum flow shows the flow.** An update may end with another maximum flow than a new index, which was the reason
       to hide it. But whoever has to send goods needs the amounts, and they are a certificate that anybody can check. The guide
       says that they depend on the history of the index; the value and the minimum cut do not.
     - **`commit_id in repository` looks at the disk**, as it always did, and so does the same question to a `RemoteRepository`. Only `load`
       answers from memory. So there is no argument that chooses between the two.
     - **Scratch arrays follow the version, not the names of its history.** Builds and searches keep a value for each node in an array
       that has a slot for each number that a node of the lineage has had, which is the fastest way as long as most numbers are in
       use. Beyond 16 slots for each node and edge they keep values for the nodes of the version only and find them by binary
       search. Each computation is compiled for both, so the usual case costs what it did. Versions just beyond the limit pay: with
       1,500 nodes among 100,000 names, `bfs` took 89 microseconds instead of 28, and with ten nodes `triangles` took 1.8 instead of 749.
     - **A lock is taken over only if it is certain that its holder has gone.** On Windows the system deletes the file with the process. On
       Linux the file says which machine, boot, namespaces and start the process has; if all are ours and there is no such process,
       it is dead. In every other case the lock stays, as before: to wait for a person is better than two writers. Because a file server
       can delete the lock of somebody who lives, a writer asks for its own lock directly before it moves the ref.
     - **A repository that is not there any more is an error**, and no writer creates its directories again. An empty mount point looks like
       a repository without refs, and a new history in it would be lost as soon as the volume is back.
     - **What an integration makes goes into one graph**, by default that of the first ontology, and what this graph had before stays, also the
       correspondences of an earlier run. Whoever makes the model anew clears the graph first. Correspondences are values: a repair
       takes them out of the alignment and never out of a graph.
     - **A limit for queries in shapes makes updates look at more.** A step in the middle of a query can give too many rows although the result
       does not change. So a validator with `max_solutions` runs its queries again for every focus node, and one without does not.
     - **A wrong `--contexts` stops a merge** and does not lead to a merge of the lines, as a document that cannot be read does: the mistake
       is in the configuration and would be there at every merge. The initial context is not written into files.
     - **The names in a linear program are the keys of mappings**, not lists beside the numbers, because whoever has names has the numbers
       in dictionaries. A result keeps the program as it was solved, so that `rhs_range` can ask it; a saved one does not, and is given
       the program. `start` is a hint, as `basis` is: it changes how long the search takes and which of several optimal flows
       comes out, never the value.
     - **The commands of a repository do what the methods do, and nothing more.** `compact` wants `--yes`, since it changes all commit IDs.
       `fetch` moves no ref, and `branch --delete` deletes only what it has read. A token comes from the environment, never from
       an argument, which other users of the machine could read.
     - **The Playground decides every conflict again at each try.** The engine names only those that are open, so the panel keeps all that
       it has seen, and sends a decision for each.
134. **What people miss first, fourth part (0.5, #853, #895, #903, #904, #906, #939, #940, #946, #947, #953).**
     - **Rules of one's own join the fixpoint of a profile, and see its triples only.** A second program that reads the entailments could
       not feed them back: what `:uncle rdfs:range :Uncle` says about a derived `:uncle` would be missing. The relations with which the
       profiles compute stay closed, because their names and columns must be free to change. A rule that derives triples cannot
       negate what depends on triples, since each rule of a profile derives triples from triples: the program is not stratifiable
       then, and says so.
     - **What rules of one's own read of literals follows from their bodies (#940).** The profile derives the types of literals and their
       differences only where a rule can read them, and it did not know the added rules. Now each of their atoms that reads one gives a
       rule that derives it, restricted by the other atoms of the body. Differences are derived for rules that name
       `owl:differentFrom`, not for every rule with a variable in the place of the predicate: there is a pair for every two different literals,
       so `t(X, P, Y)` would reach ten million facts with 3,200 literals, and whoever writes it means the data.
     - **A `SERVICE` inside `EXISTS` is written anew with the values in it (#939).** `EXISTS` puts the values of a solution into its pattern,
       also where a join does not reach, under `MINUS` and in filters. `VALUES` behind the pattern is a join. Elsewhere the text of the
       query goes to the service as it is, and `VALUES` follows.
     - **A fact `t(S, P, O)` with a value that no RDF term is does not hold**, and is no error, because whether a rule gives one depends on
       the data. A constant of this kind in the head is an error, since no data can make it right.
     - **`max_updates` bounds the exact repair only, by 10,000 as long as nobody says otherwise.** Without a limit, twelve correspondences
       that exclude each other took six seconds. The exact repairs that we have measured take about four updates for each unsatisfiable
       class, at most 478, and the greedy repair takes at least one for each correspondence, 1,197 for the anatomies of the mouse
       and of man. So 1,000 would have ended some exact repairs before they were dearer than the greedy one.
     - **Integer programs are for small programs with a proof.** The order of the search is fixed and rounding is its only heuristic,
       without cutting planes, presolve or threads, so each step has the certificate of a linear program and the counts are the
       same everywhere. Large programs belong to SCIP and HiGHS, whose plans can be checked here. An optimum of integers belongs
       to no basis, so it has no duals and no ranges, instead of those of one of its linear programs, which would answer another
       question. There is no limit of nodes by default: a call without an answer after some number of nodes would be an
       error for programs that need more, and calls can be stopped.
     - **What explains a result of SHACL is computed when somebody asks**, and not kept beside it, because few results are ever explained and
       the shapes inside can be many. It consists of results, so a negation has none: there a node conforms that should not, and
       SHACL has no result for that. In a recursive shape, an explanation never leads back to what it explains.
     - **Imports of shapes come from the caller**, as contexts of JSON-LD do, and a missing one is told and no error, because a shapes
       graph often names a vocabulary that has no shapes. If the shapes are not well-formed, the error names what is missing.
     - **`store` and the transfers stay fast and look for no holes; `verify` and `repair` do (#895).** To check on the way that everything below a
       stored commit is there would make each `publish` read the whole history. Nothing but a disk makes such holes, since a commit
       is written after those that it builds on and only `gc` deletes. So there is one function that reads everything, for a
       timer of the owner, and one that mends. A repair never deletes the damaged file before the good one is in its
       place, and it moves no ref.
     - **Times move only if somebody asks for it (#895).** A time that a program gives is data. To change it in silence, because another
       writer was faster, would make "when was this known" wrong without a trace. With `times="move"` it means "not before this
       moment", which is what several writers with clocks of their own can promise. A flag for the repository would change what
       a call means that does not show it.
     - **What is known about a value that must exist is said about the restriction, not about a new individual.** The rules of OWL 2 RL
       create none, and rules that do need not end. So `vtype(P, D, E)` says that whatever `P some D` requires is in `E`: its arguments are
       nodes of the graph, there are finitely many, and what follows for the class is sound. These facts are no triples, so the
       closure stays that of OWL 2 RL. What needs several values at once, or `owl:allValuesFrom`, is not followed, and the guide says so.
     - **A shapes graph without a name of its own can be one that an import names, and nobody can know.** If the graph has several roots
       (`owl:Ontology`), no warning says that one of the imports is missing or read twice (#947). An explanation of a result never holds a
       result of the same shape and node: with cycles between nodes, the first way that is found counts, so names do not matter.
     - **A stopped engine of a page moves its indexes again.** The page keeps what was asked, not the state: after a stop it makes each
       index at its first version and moves it as before, so counters and answers are those of an engine that never stopped (#946).
     - **A search for cliques with a limit begins with the fast search (#953).** The search in the order of the nodes gives the first cliques
       soon and can look in vain for ever after the last one; the one with pivots has no order and always ends as soon as it can. So the second
       one says first whether there are more than the limit, and after 256 steps without a clique the first one asks it about the
       rest of the branch.
135. **Long histories are kept in packs (0.5, #896).**
     - **A pack is never changed.** It is written under a random name, synced, and then holds its commits for ever; what is joined or
       collected is written into a new one, and the old one goes when the new one is durable. So readers need no lock, and whatever
       stops a writer, every commit is in at least one place.
     - **A record can be read without the index.** Each object has its ID, its time and its length before it. If the index is damaged,
       `repair` finds the objects all the same.
     - **The first pack changes the marker of the repository**, once and for ever, so that versions that do not know packs refuse it instead of
       missing commits. Below 64 commits at once nothing is packed by itself, which keeps small repositories as they were.
     - **`gc` writes a pack anew when a quarter of it is garbage**, which bounds what is lost to a third of what is needed, and what is written
       to four times what is freed. With a minimum age of zero it always does. What stays counts in the report, because `gc` would
       otherwise seem to have forgotten it.
     - **There is no compression and no difference between objects.** An object holds the changes of one commit already, and the
       bytes of an object are what its ID is made of.
     - **One place knows where the copies of a commit are** (#965): in a file, in packs, and both in the trash, and in which order to look
       while others move them. Each function had its own way through these places before, and most mistakes after a loss or a damage came
       from one that had missed one of them. If the copies differ, the intact one counts, wherever it is.
     - **The end of a damaged pack is a hint** (#985). Its last bytes say where the records stop, and one wrong bit there made readers stop too early and
       `repair` delete the rest. Now the records are read for as long as records follow, whatever the end says.
     - **A walk through a history looks for new packs once, when it begins.** It reads only the headers of files, and compares each with a copy in a pack, if there is
       one. With an old list of packs, a handle that was open believed a damaged file. Rejected: to check the hash of every file, which costs as
       much as loading the history.
     - **What begins again because others move files has an end.** After a hundred turns there is an error with the name of the file: a state that
       nobody has thought of must not become an endless loop with a lock in its hands.
     - **`gc` works in rounds** (#966). The first one deletes files, packs that are garbage as a whole, and what is in the trash. Each later one
       writes one pack anew, the one with the least to keep first, and deletes the old one before the next begins. What garbage in a pack that
       still waits builds on waits with it, so every commit outside of the trash has its history, wherever a collection stops. Before,
       all packs were written first, and a full disk stayed full.
     - **A collection deletes nothing that it has not listed when it began.** It takes the packs from one list. A second look between two
       steps found a pack that somebody had written meanwhile, knew nothing of its commits, and would have deleted it.
     - **What is needed again comes back at once** (#1015). A collection finds in its second look that a history is needed after all, or a
       writer finds it in the trash. Both stored it commit by commit, each with a sync and up to eight lists of the packs. On a busy machine that
       took a minute for 71 commits, and whoever waited for the lock gave up. Now they store it like any other commits: many as one pack, after
       one list of the packs. Where the bytes of a commit are compared with its ID, every copy will do that the handle knows. Where only its
       header is read, a copy in the trash counts only with a new list, because a damaged one there must not hide an intact one that somebody
       has written since. Rejected: a lock that is fair to all who wait for it. Each long wait was for one holder. A program that collects in
       a loop without a pause can keep others out, but that is no reason to leave files for everybody who waits.
     - **Who may not write into `packs` writes files.** The directory belongs to whoever writes the first pack, perhaps an administrator. A
       `publish` of 64 commits must not fail for that, and only takes longer.
     - **`repair` mends what refs reach, and no refs.** What no ref reaches may be garbage, and `verify(unreachable=True)` names it.
       Where a damaged ref has stood nobody knows for sure, so its owner sets it again.
     - Rejected: packing by itself after every so many commits (a `publish` would sometimes take seconds, in a process that did not ask for
       it), a file per ref (commits belong to many), a database file (a lock for every reader, or a dependency).
136. **Clients speak TLS with a library that is there already, and servers can refuse a push (0.5, #957).**
     - **The core has a trait for connections and no TLS.** A TLS crate would be in every wheel, with updates of its own for every hole that is
       found. Python has OpenSSL and the certificates of the system, and applications in Rust have chosen a library. HTTP, its limits
       and its timeouts stay in the core, whoever opens the connection. The server goes on without TLS: certificates, their renewal and
       old clients are what proxies are for.
     - **No option turns the check of certificates off.** Whoever needs that can write it: `context` is an `ssl.SSLContext`.
     - **A push is judged before the ref is locked**, so that a check that takes long keeps nobody else from pushing, and again if the ref has
       moved. Nothing is sent to the client meanwhile. Interim responses (`102`) would keep the connection of our client alive but not that
       of the proxies between, whose timeouts have to be set all the same.
     - **What was refused leaves no trace in memory.** Whoever may push could otherwise fill the memory of the server with graphs that it does not
       take. What a ref holds stays, or each push would read the whole history of its ref again; other refs are read again after sixteen more
       checks, which is the price of a memory with a bound.
     - **The threads of a server know its check only by a weak reference.** A check is often a method of the object that has the server. With a
       plain reference the garbage collector could never tell that nobody else has the two, and the server would run for ever.
     - **A check gets one object, not three arguments** (#968). So a later version can say more about a push, as this one began to say who
       pushes, without a new signature for everybody.
     - **Users are tokens with names.** The client sends no name, which it could make up. There are no passwords, groups or rules on the server: what
       somebody may do is said by the check, in code that its owner can read.
     - **A shapes file that imports something else is an error for `serve`, and a warning for `merge`** (#967). In a merge somebody looks at the result.
       Nobody looks at a server, whose check would let more pass than its author wanted.
     - **The end of a process waits for running checks,** as Python waits for its threads. Before 3.14, Python ends a thread by force that takes the
       interpreter too late, and frames of Rust do not survive that. Daemon threads in an `https://` request are not waited for: each of their
       calls into Python takes a tenth of a second at most, and the next one is refused.
     - **A client keeps one connection for ten seconds, and a server fifteen** (#969). The server waits longer, so that it seldom closes a connection just
       when a request is on its way. If it does, the request goes over a new one and does not count as an attempt: every request can be
       sent twice. An idle connection gives its place to a new client, and so does one that has said nothing for a second since it came, so
       64 clients that are silent keep nobody out. Threads that share a client have up to four idle connections (#986): more would only take
       places at the server.
     - **A request may have arrived only if its first byte was sent** (#986). Then a refusal because the ref is ahead can be the answer to the second of two
       deliveries, and the push has succeeded if its commit is in the history there. If no connection came about, the refusal is the answer.
     - **Redirections are not followed.** The token would go wherever an answer says. The error names the address, and its owner can use it.
     - **Only a judgment refuses.** A `ValueError` or an error of the library about the graph is one, and its text goes to the client. Everything else that
       a check raises is a mistake of the server's owner: the ref stays, the text stays on the server, and the client learns
       only that the check failed.
137. **Queries look only where an answer can be, fifth part (0.5, #959, #960, #961, #970, #977, #978, #981, #982, #989, #990).**
     - **A lookup is chosen by what it takes, not by what it leaves.** The nodes of a label come in the order of their IDs, those of a range have
       to be sorted. One function says what each lookup costs, and what does not pay is no candidate.
     - **A lookup never hides an error.** `MATCH (h)-[:R {x: 1 / 0}]->(n)` fails if `h` has any relationship of this type. So the edge between two
       bound nodes is looked up only if no property of the pattern can fail, and the end of a shortest path is asked first only if
       that changes no error.
     - **The index of SPARQL belongs to the versions, like those of Cypher.** Decision 70 refused indexes that every edit pays for. This one is made by
       the first query that needs it, and moved on by the first query on a later version; edits do not know of it.
     - **A standing query keeps its joins until they are twice as bad**, because a new order opens the whole input again, and two relations of
       about the same size would change places for ever. Where the order of the rows shows it (pages, `DISTINCT`, groups), it still
       turns with the ordinary plan, since the rows have to be those of a fresh query.
     - **Datalog plans twice:** first by the bound columns, which says whether a rule can be evaluated at all, and then by the sizes of what is there. Updates
       keep the plans until a relation has 8 times the facts that it had then, or an eighth. That depends on the versions and not on who asks, so
       their work stays the same for everybody. `max_work` and `stats["work"]` are exact for a version of the library, and can change with the next one.
     - **What a subquery answers is treated like the degree of a node** (#977). Where it may differ between two versions, a variable that the subquery
       takes from outside counts as changed, and the rows that hold it are evaluated again. The relationships of the pattern lead from the change to
       this variable. If they do not, the change can concern every row, and the version is evaluated from scratch. Rejected for now: to keep the number
       of matches for every row that asks. It would save the look at a node's other relationships when the last match of an `EXISTS` goes, and take
       memory for each row, also for those that nothing ever changes. What a comprehension lists is read outside of it, also by other subqueries,
       which come later in the text. So a change goes back from the last subquery to the first, once, through every list that holds a node with
       another answer. (Rounds until nothing new came up led through the whole graph, and stopped at a node that had been marked for another reason.)
     - **A subquery is a query with changes of its own** (#989). It begins with what differs in the things that it reads itself, and with the elements
       that the subqueries inside it have found: a node that an inner one takes from the outer one has changed for the outer one. If both take
       it from outside, it goes on to whoever asks. What its `RETURN` makes of the matches is not looked at, because it changes only with them.
     - **`COUNT { ... }` stops when the comparison is settled** (#978), so an error that only a later match raises is not raised, as with `EXISTS`. A query
       that wants to hear of every error asks for the number itself.
     - **Cypher has its own index of types** (#970). A type is the attribute `type` of an edge, and a predicate of SPARQL is the key of a parallel edge, so
       one index cannot serve both. It is made and moved by the same code as those of labels and values. A statement that stands at a node with
       many relationships does not make it, because it would often pay for the whole graph to save a look at one node, and neither does one
       that wants a page, whose rows often come at once. What they try is counted instead. When that has cost as much as the index, it is
       made, by a statement that starts over or by the next one: so it costs about twice the best choice at most.
     - **The index of types has the ends of each type in two orders** (#981), by the first and by the last node, so that those of one node are together in
       either direction. The type itself is there once, so two orders take less than the one before, which had it with every relationship. The other
       properties of relationships have the index that those of nodes have. It is made only where nothing is asked of the nodes.
     - **What counts for `max_rows` depends on the statement and the graph alone.** A pattern that is searched backwards leaves out starts, and with them
       trails that a limit counts, and which way is taken depends on the sizes and on the indexes that earlier statements have left. So with a limit no pattern is
       searched backwards over a variable length. Rejected: to say that the count may be smaller, because then nobody can choose a limit.
     - **What cannot fail is decided in one place** (`query/seek/sure.rs`), once for each check of a statement, and the matcher of `query`, that of standing queries and the marks of
       subqueries read it from the plan. They had two rules, and one found an error that the other did not look for. It knows what each variable
       holds, so a property of a node, a pattern predicate and a subquery of such checks count as safe. Everything that it does not know can fail.
     - **An answer that is the same for all rows belongs to the version**, with the rows of a standing query. An update that needs the new one does not pay for it from its budget,
       because an evaluation from scratch goes on with it. `query` keeps it for its run, and a statement that writes until the next clause that
       changes the graph (#990).
     - **A chain of comparisons stays several conditions**, since `1 < COUNT { ... } <= b.x` can leave out rows before `b` is bound. What stands in the
       middle is evaluated once for those that are checked together.
     - **There is more than one way back to the start of a pattern.** The one that begins with the fewest nodes is tried first, and the next one if it
       leads through a node that very many are connected to. Together they may take twice the work of trying all nodes.
     - **A trail is a link to the one before it,** with a hash and a jump back, so that matches of any length compare and hash in no time and share
       what they have in common. A list for each match is simpler, and takes the square of the length. A match that an update finds is put on
       the links of its neighbors in the result, since the search that found it knows nothing of them. (A table of all links would find
       every common beginning, also of rows that an `ORDER BY` has parted, and take as much memory as the links.) The search, the key of a match, a path and
       the list of `-[r*]->` are the same links (#982). Whoever reads a whole list writes it out for that and does not keep it: that would be the square again.
     - **Histories have the dynamic policy.** The conservative one is there for an index that somebody keeps, whose updates never cost more than a
       rebuild. Nobody keeps the index of a history, and the answer is the same.
138. **What a release would upload is built and tried without a release (0.5, #999).**
     - **CI cannot build it on the way.** Its wheels are linked against the system of the runner, so they carry a tag that PyPI refuses, and they
       run on nothing older. Building all of them for every push would take hours of machines that a change of the library does not need.
       So this is a workflow of its own that somebody starts.
     - **Every wheel comes from the one sdist**, not from the checkout. A file that is missing in it breaks the build here and not the first
       installation from source.
     - **A tag is a promise about systems that are not there while a wheel is built.** So each wheel is installed by pip on another one, as old as
       a runner or an image can be, and passes the acceptance tests there. A tool that reads the symbols says the same for Linux, but not whether the
       wheel works.
     - **The workflow may read and nothing else.** It has no secret, sets no tag and uploads to no registry. Whether and when there is a release is a
       decision of the owner, and a workflow that could publish would have to be trusted with it.
139. **A release uploads what was checked, after an approval of the owner (0.5).**
     - **Two workflows.** The candidate builds and tries, and may only read. The other one uploads and builds nothing: it takes the files of a candidate
       that has passed, compares their checksums, and wants the commit to be in `main` and the pages to speak of a release. So nothing can be
       published that was not tried, also if somebody starts it by mistake.
     - **Each registry is an environment of GitHub that asks the owner**, for `main` only. If that protection is gone, the workflow stops, because GitHub
       creates a missing environment on its own, without any protection.
     - **There is no token for PyPI.** It trusts this workflow of this repository, and gets a signed statement with each file about where it comes
       from. crates.io does so only for a crate that exists. Its first version needs a token, which is a secret of the environment and can be
       deleted afterwards.
     - **Cargo uploads only what it packs itself.** So the crate is packed again, and has to be the one that was tried, byte for byte.
     - **The candidate is one of the last commit of the pull request**, which a merge commit leaves in the history of `main`. So everything has been
       tried before the merge, and a page that says `pip install` is not hours ahead of PyPI, as long as a candidate takes.
     - Rejected: an upload from the owner's machine (it would need a token there, and Git may change line ends on Windows), and a release
       for every tag that is pushed (a tag is made in a second, and an upload cannot be taken back).
