# Chronograph 0.1 • implementation and verification mandate

You own delivery of a fast, correct, embeddable versioned graph computation library. Execute through G8. Write code now, test it, profile it, correct it and verify installed packages. This document is a build contract. A design document, a simulated benchmark, a demo-only prototype or a list of tickets will not fulfill it. Communicate in Japanese. Use English for code, documentation, comments and test names. The name Chronograph is provisional. Use local Python import chronograph and a distinctive local Cargo workspace name. Check package collisions before any later public naming decision. No publication, repository creation on external services, push, paid service, telemetry or upload in this job.

## 1. User outcome and scope

A developer has a large weighted graph and wants to ask what would happen if a few links changed, repeatedly, from the same baseline. They should compute shortest paths once, evaluate separate scenarios without copying the full graph or index per branch, compare results and retain the original. A second user wants to track whether nodes are still connected after edits. A third wants to implement an additional algorithm in Rust without touching storage internals.

Prioritize, in order: correctness and explicit semantics, reproducibility, bounded memory across branches, ergonomic APIs, measured performance. Keep the package usable without a service, files, credentials, LLM or cloud. This release models discrete version history. Commit order is not real-world event time. Do not present a path across snapshots as a time-respecting path.

Required: directed and undirected simple graphs, isolated nodes, exact nonnegative integers, immutable versions, cheap branching, structural and distance diffs, BFS, DFS, single-source Dijkstra, persistent incremental SSSP, insertion-only undirected connectivity index, explicit correct rebuilds, public Rust extension surface, Python bindings, bulk import, tests, benchmarks and installable packages. Non-goals: property bags, parallel edges, negative or floating weights, all-pairs, distributed storage, transactions across processes, merge, time windows, arbitrary historical corrections, PageRank, temporal paths, GPU, GUI and WASM. Record these as future ideas, do not delay G8 for them.

## 2. Autonomous delivery policy

- Inspect all repository instructions, status, existing APIs, toolchains, platform, available memory limits, disk and baseline tests first. Preserve user changes and existing licensing. In a new repo prefer a Cargo workspace with core, Python and bench crates; src-layout Python wrapper, pyproject, examples, docs, benches, scripts and CI. Keep the native core independent of Python. Pin a verified stable Rust toolchain and matching rustfmt/clippy, Python 3.11–3.13 regular CPython, PyO3 and maturin versions with compatible metadata. Record actual versions, MSRV and dependency choices. Use isolated environments. Prefer local caches when offline. Do not invent crate APIs, releases or checksums.
- Work in dependency order G0 through G8. At each gate produce failing tests first, the smallest functioning implementation, regression tests and evidence. Continue to the next gate without asking permission for routine local work. If blocked, isolate the dependency and keep building unaffected parts. No hidden fallback to pure Python, guessed benchmark results, ignored tests, test-only hardcoding, arbitrary sleep, disabling warnings or erasing evidence. No privileged changes, destructive cleanup or modifications outside the workspace apart from normal approved tool caches. Do not use credentials.
- Make reasonable reversible decisions, explain important tradeoffs in one short decision log. Bound initial investigation to immediate decisions. Do not spend a session generating documentation before running the first slice. Preserve acceptance/test_public.py unchanged; if an actual spec conflict is proven, document it and add a separate reproducer before resolving transparently. Do not import the acceptance reference into product code.
- Update STATUS.md after each gate and before interruptions with PASS / FAIL / BLOCKED / PENDING, exact commands, tool versions, counts, artifact paths, remaining risk and next command. Mark superseded results stale. Capture source fingerprint including uncommitted inputs, not only HEAD. Keep raw large artifacts local under ignored build/evidence/. Commit-sized changes are encouraged but do not commit unless authorized. On resume inspect actual files and evidence. Do not start over.
- A gate passes only when its tests actually run. Treat unavailable OS, machine capacity and dependency downloads as evidence gaps. Finishing supported local work is required even when remote CI is unavailable.

## 3. Freeze the developer contract first

This script must run unchanged on an installed wheel. Publish it as examples/what_if.py and execute it in CI.

~~~python
import chronograph as cg

g = cg.Graph(directed=True)
for n in ("Tokyo", "Nagoya", "Osaka", "Fukuoka"):
    g.add_node(n)
g.add_edge("Tokyo", "Nagoya", 3)
g.add_edge("Nagoya", "Osaka", 2)
g.add_edge("Tokyo", "Osaka", 9)
g.add_edge("Osaka", "Fukuoka", 4)
base = g.commit("baseline")
paths = cg.sssp(base, "Tokyo")

express = base.branch()
express.add_edge("Tokyo", "Fukuoka", 6)
fast = paths.at(express.commit("new link"))

outage = base.branch()
outage.remove_edge("Nagoya", "Osaka")
slow = paths.at(outage.commit("closure"))

assert paths.distance_to("Fukuoka") == 9
assert fast.distance_to("Fukuoka") == 6
assert slow.distance_to("Fukuoka") == 13
assert fast.mode == "incremental"
assert slow.mode == "rebuild"
assert paths.diff(fast) == {"Fukuoka": (9, 6)}
assert paths.diff(slow) == {"Osaka": (5, 9), "Fukuoka": (9, 13)}
print(fast.stats, slow.stats)
~~~

### 3.1 Graph and versions

- Graph(directed=True) is a mutable working branch. IDs are nonempty Python str / Rust UTF-8 strings. Compare exact values, no normalization or locale. Empty string invalid. No implicit node creation. Intern to efficient stable handles if useful; never recycle handles into older snapshots or use branch-local numeric IDs as global identity across siblings. Compare graph states by external ID. Support self-loops. Directed orientation matters; undirected pairs stored once logically, accessible from either side. A self-loop counts as one edge.
- add_node(id), remove_node(id) including all incident edges, add_edge(u,v,weight=1), remove_edge(u,v), set_weight(u,v,weight). Mutators return None. Duplicate node/edge ValueError. Missing node or edge KeyError. Non-string IDs, bool and non-int weights TypeError; negative weights ValueError, >2**64-1 OverflowError. Perform explicit validation before PyO3 numeric extraction. Include zero. No wrapping or saturating on overflow. Distances u128 with checked addition and separate unreachable marker; convert exactly to Python int. Failed edits leave the entire state and pending change set untouched. Reject cross-engine objects cleanly. Re-adding a removed node never resurrects incident edges.
- Provide add_nodes(iterable) and add_edges(iterable_of_triples) as atomic batches, including generator errors mid-batch and duplicate undirected pairs. No per-edge FFI round trip when passing one bulk batch. Stage changes and swap on success. Document bounded chunks for very large ingestion. Keep the native benchmark construction separate from FFI benchmark times.
- commit(message="") freezes current workspace, returns Snapshot and advances that workspace's parent. Every commit, even an empty one, has a distinct ID within its lineage. Snapshot.branch() returns an independent mutable Graph starting at that exact version. No edits leak to siblings or parents. Only committed snapshots are algorithm inputs. Reject a Graph where Snapshot required. A root has no parent. Single parent per commit, many children, no merge. Snapshot remains readable after original workspace or Python owner is destroyed.
- Expose snapshot.version_id, parent_id, message, directed, node_count, edge_count, has_node, has_edge, weight(u,v), nodes(), edges(), neighbors(u). Public lists sorted by UTF-8 byte order. neighbors returns outgoing (id, weight) tuples. Missing endpoints for membership predicates return false, lookup failures raise KeyError. IDs need not be reproducible globally. Do not use wall-clock order for lineage. Role of an opaque ID, its stability and absence of durable storage must be documented.
- cg.diff(old,new) works between any snapshots of the same lineage, including siblings and reverse direction. Reject unrelated roots with ValueError. Return sorted added_nodes, removed_nodes, added_edges and removed_edges with (u,v,w), and weight_changes with (u,v,old,new). In undirected output canonicalize u<=v. Changes are net effects, no double-counted incident removals or add/remove pairs. Editing a weight is one change. Removing a node then restoring the same ID is interpreted by final membership. Empty diff for net-zero edits. Diff of distant siblings may use materialized comparison initially; document measured complexity. Prefer path-delta combination for related snapshots. Never expose a full scan as a constant-time diff.

### 3.2 Algorithms and interpretation

- cg.bfs(snapshot, source) and cg.dfs(snapshot, source) return the reachable IDs in visit order, source first. BFS marks on enqueue. DFS iterative with explicit stack frames equivalent to recursive sorted-neighbor preorder. Cover cross-edges and deep chains. No recursion per vertex.
- cg.shortest_path(snapshot, source, target) returns one minimum-cost path as list, [source] for self, None when target exists but unreachable. cg.sssp(snapshot, source) returns immutable Paths exposing source, version_id, distance_to(node), path_to(node), at(descendant), diff(other), mode and stats. Unknown nodes raise KeyError. Missing source in target rejected. No paths or distances for unrelated lineages. Keep tie policy explicit: sorted neighbor iteration, deterministic heap ties and strict improvement only. Incremental results may retain a different valid equal-cost route than full recomputation. Require equal distances and valid deterministic witnesses for the same schedule. Guarantee no predecessor cycles under zero weights. Check each returned witness has valid edges, correct endpoints, no repeated vertex and exact total cost.
- Paths.diff(other) requires same source and lineage, accepts siblings, returns sorted dict of changed distances keyed by external ID with (old,new). Compare nodes present in both versions. None means unreachable. Use cg.diff for added/removed nodes. Changes in witness alone do not count. Include tests for disconnection and reconnection. Output-sensitive performance is optional; avoid a hidden full diff in every normal query.
- cg.connectivity(snapshot) accepts only undirected graphs. Return immutable Components with version_id, component_count, connected(u,v), at(descendant), mode and stats. Include isolated nodes and loops. A node connects to itself. Unknown node KeyError. Refuse directed inputs rather than guessing weak vs strong connectivity.
- Both index types: initial mode "build"; at(same_version) may return self; at(strict_descendant) supports a chain, never an ancestor, sibling or foreign lineage. Reject invalid targets with ValueError, fail without corrupting prior index. Repeated at calls starting at the parent must stay independent. For an eligible version path, including empty edits, mode "incremental". Unsupported edits trigger "rebuild" with a reason, never a stale result. Expose read-only stats or a defensive dict with mode, reason, version_steps, changed_edges, scanned_edges, successful_relaxations (SSSP), and shared/copied units when measurable. Define counters in documentation and test them against known tiny graphs. Do not fabricate internal allocation counts.

## 4. Implementation guidance and proof obligations

### Storage

Select a persistent ordered map/trie or persistent tree of fixed-size chunks with independently shared adjacency buckets. Prototype two options with measurements if uncertain. A root clone should share graph and index pages. A single edit must not clone the entire outer map, all labels, all adjacency lists, all distances or all parent entries. Arc around a monolithic Vec followed by make_mut on every branch is not sufficient. Separate bulk baseline construction from persistent mutation. If using flat CSR for a baseline plus edits, bound overlay depth, implement efficient adjacency iteration and include materialization cost in measurements. No hidden full copies in Python wrappers, diff creation, metadata or debug counters.

Maintain forward and incoming adjacency or an equally documented deletion strategy. Keep atomicity between both indexes. Keep changes since last commit as compact normalized edits. For repeated updates retain original before and final after value. Derive immutable version metadata without retaining every ancestor's entire materialized graph unnecessarily. A child needs enough lineage information to derive deltas from a retained ancestor. Avoid strong parent-child cycles and global registries pinning dropped branches. Avoid recursive destruction overflowing the stack on long histories. Test drop behavior with weak references or live counters. Explain which metadata stays live. Treat history compaction as explicit if implemented. Bound caches and include lineage, version, directedness, algorithm, source and options in any key. Avoid caches until needed.

Prove storage sharing with internal tests using pointer identity or allocation instrumentation on untouched subtrees. Instrument graph storage separately from algorithm state. Require that branch creation and unchanged snapshot reuse do not enumerate vertices or edges. For single sparse edits demonstrate that unrelated adjacency and untouched index regions are shared. Document actual asymptotics of map access, adjacency iteration, version lookup, diff, edit, commit, branch, path reconstruction and drop. Account for sorted output.

### Incremental SSSP

Full build uses Dijkstra with a min-oriented priority queue and stale entry rejection. Maintain persistent distances and predecessors together. For a child, allow isolated node additions, edge insertions, equal weights and decreases. Treat removal of an existing node, deletion of an existing edge or weight increase on any traversed normalized commit as requiring a full rebuild over the final snapshot. A missing source at the target is an error. Net-zero changes within one commit may disappear. Eligibility over multiple commits is deliberately conservative.

For eligible updates:
1. Share the parent's state with a new result and make newly added vertices implicitly unreachable.
2. Collect changed arcs along the path; resolve final weights, deduplicate in stable order, expand both directions for undirected edges once. Seed a queue only for strict improvements reachable from known distances.
3. Pop smallest tentative distance, discard outdated entries and relax all outgoing arcs in the target adjacency. A newly reached tail must propagate through other inserted edges even if their first seed check failed. Use checked sums and no equality rewrite. Never mutate ancestor storage.
4. Stop when the queue empties. Preserve predecessors for unchanged distances. Confirm unreachable insertions, reversed input chain, new zero-cost cycles, a newly reachable component, a non-improving shortcut and a near-global improvement. Do not run full Dijkstra as an internal validation in release builds.
5. Document the argument: old distances remain upper bounds; any strictly shorter path requires a changed arc. From the first improving frontier, relaxing all outgoing arcs propagates every improvement. Worst-case affected region may be the whole graph. Document heap and persistence overhead in terms of scanned edges and changed labels.

### Incremental connectivity

Use persistent disjoint-set union with union by size/rank. Avoid mutating find during read-only queries. Add new vertices as singleton components. Union new unordered edges; weights have no effect. Loops and redundant unions leave the count unchanged. Rebuild on node or edge removal. Explain the storage cost of find and union with the chosen persistent map. Do not claim inverse Ackermann time without justification. Compare against a fresh undirected traversal. Include a long chain of sibling branches with different union outcomes.

### Extension contract

Expose a small safe Rust read interface for immutable views and normalized deltas. Add a public trait equivalent to build(view) -> Result<State> and advance(previous: &State, delta, target) -> Result<Updated<State>> with mode and fallback reason. Library validates lineage and passes a consistent source/target delta. State must not borrow temporary iterators. Require a separate integration crate or external Rust consumer example implementing a third algorithm (e.g. number of self-loops or out-degree histogram) using only public APIs. Verify it on two branches and a deletion. Do not force all graphs or traversals through dynamic dispatch. Keep PyO3 outside the algorithm core.

## 5. Delivery gates

### G0 • Reproducible foundation
Run python acceptance/test_public.py --oracle-only. Then run the complete acceptance script in an isolated environment and capture the initial missing-package failure. Check import provenance so another installed package named chronograph cannot satisfy tests. Create minimal build metadata, ignore build artifacts, record environment, verify a trivial core test, and add repository verification commands. Prefer cargo test --locked and a clean isolated wheel build. Separate PyO3 extension-module linking options from native test builds. Resolve any Windows toolchain prerequisites via documented user-level options. Do not claim release support on missing platforms.

### G1 • Working vertical slice
Demonstrate through a compiled Rust example: create graph, commit, calculate distances from Tokyo, branch twice, modify one edge on each, compute fresh answers 9 / 6 / 13 and verify parent. This early phase may use explicit full recomputation. Implement the persistent representation and failures in section 3. Add sibling isolation, drop and sharing tests before moving on. Do not implement branch by serializing the graph.

### G2 • Static algorithms and version comparison
Complete BFS, iterative DFS, Dijkstra, witnesses, structural and distance diffs. Test empty, singleton, disconnected, dense, DAG, loops, antiparallel arcs, zero-weight cycles, equal alternatives, Unicode, two maximum weights, duplicate edit rejection, incident edge cleanup, snapshot read-only semantics, inverse diff symmetry, multi-commit diffs and net-zero edits. Reconstruct target from diff in a test and compare logical graph content. Validate deterministic behavior under varied insertion orders for static calculation.

### G3 • Incremental shortest paths
Implement section 4 and bind observable counters. Keep a sibling pair alive while advancing another 100 generations. Verify one distant descendant with added nodes, an adversarial reversed chain of newly inserted arcs, a complete improvement cascade, growth from unreachable, a change to an irrelevant edge, nonmonotone intermediate commit, deletion of source and zero-cycle predecessor safety. On a graph with at least 10,000 nodes, insertion wholly within an unreachable component must visit no full existing adjacency. Verify zero full index rebuilds in that case. Compare all results to fresh Dijkstra and an independent small-graph oracle.

### G4 • Connectivity and Rust ergonomics
Implement persistent union-find, mode semantics, public trait, external algorithm example and public rustdoc examples. Compare a dynamic index against recomputed components through randomized histories. Test multiple concurrent read-only queries via Rust threads with independent branch edits, retaining parent correctness. Prove Send + Sync for snapshots and indexes when advertised. Include a failure test for a user algorithm reporting an error without invalidating the graph.

### G5 • Python package
Build real native wheels using a pinned compatible maturin/PyO3 pair. Provide typing stubs, py.typed, module docstrings, signatures, useful repr, Python exception mapping, keyword arguments, bulk operations and the section 3 script. Test immutable snapshots and index lifetimes across gc.collect. Release the GIL for significant pure Rust operations only after owning all required native references. Avoid live Python references in released sections. No unsafe custom Rust unless essential, documented, audited and covered. Errors must cross FFI as exceptions, never panics. Install the wheel into a fresh environment. Run python -I /absolute/path/to/acceptance/test_public.py from outside the repo and verify the loaded native module belongs to the new environment. Run a typed Python consumer and quickstart without editable installation.

### G6 • Independent correctness campaign
Use proptest or equivalent reproducible Rust generation with shrinkable edit streams. Generate at least 1,000 small directed and 1,000 undirected version-tree histories in full mode, each with at least 20 edits, varied parents and batched commits. Separate quick fixed-seed PR subset. Compare logical graph state against simple maps, SSSP against Bellman-Ford or Floyd-Warshall, connectivity against traversal. Recheck a random ancestor and sibling after edits. Include edits that should fail and prove atomicity. On failure save seed, exact minimized operations, parent indices and expected/actual discrepancy to an ignored file; promote sanitized reductions into regression tests. No test may compare solely to the same production implementation.

Additional identities: adding edges or lowering costs cannot increase a finite distance on persistent nodes; inserting into an undirected graph cannot split components; reverse diff inverts added and removed elements; A diff A is empty; applying independent commuting edits yields equal graph content. For a 100,000-vertex directed chain, iterative DFS and witness construction must finish without stack overflow. Stress deep-history drop in an isolated subprocess. Run deliberate mutation controls in disposable copies: wrong undirected orientation, skipped decrease propagation, misreported rebuild, shared sibling state and stale union after deletion. Each must be caught by a specific named test. Never alter the original checkout for negative controls.

### G7 • Performance evidence with honest baselines

Build a release-mode Rust CLI benchmark harness plus a cross-platform Python runner. Keep benchmark graph generation deterministic with a fixed RNG algorithm, documented generator version, topology, seeds and edit plan. Instrument allocation sharing, changed labels, heap work, edges scanned and rebuild counts. Time native kernel and Python end-to-end separately. No timed prints. Prevent dead-code elimination via consumed query results. Use independent processes for peak memory by method and no cross-method warmed result cache.

| Profile | Vertices | Logical edges | Siblings | Edits each |
|---|---:|---:|---:|---:|
| smoke | 1,000 | 5,000 | 10 | 5 |
| standard | 50,000 | 300,000 | 100 | 30 |
| target | 1,000,000 | 10,000,000 | 1,000 | 100 |

Mandatory smoke and standard when safe. Target is an explicitly reported stretch benchmark, not a prerequisite for the core. Before large runs estimate memory from a smaller measured pilot, available RAM and process/container limits, disk and time. Cap the run at a conservative configurable share of available resources. Skip unsafe runs with an exact reason and command for a larger host. Never extrapolate target measurements. Do not hold 1,000 deep copies merely to produce an OOM. Streaming many scenarios and retaining many versions are two distinct benchmark families.

Compare the following with the exact same logical graphs, changes, source and query set:
A. Conventional independent adjacency copy plus fresh Dijkstra for each scenario.
B. Persistent branch plus fresh Dijkstra for each scenario.
C. Persistent branch plus incremental index, including true rebuilds for unsupported operations.
D. Optional NetworkX baseline on smoke or a feasible matched subset; record version and equal semantics. Use A vs B for storage impact and B vs C for incremental impact. Include conversion of the initial graph separately. Never claim superiority to an unmeasured system.

Workloads: sparse ring plus shortcuts, small directed grid with local improvements, disconnected components, hub-and-spoke, and a chain with one high-impact shortcut. Include non-improving additions, a locally improving cohort, global improvements, weight decreases, deletes requiring rebuild and mixed multi-commit edits. For connectivity use undirected equivalents and compare against rebuild. Use a separate source-connected graph so improvements cannot all be no-ops. Label realized affected fraction in every row. Do not claim that a small edit always has a small impact.

Time baseline ingestion, first index, branch creation, edits, commit, index update or rebuild, fixed probe queries, full diff/materialization, destruction, and complete repeated workflow. Report one-time costs and amortization separately. For one matched end-to-end table include initial setup and materialization. For kernel timings validate outside the timed block and disclose the exclusion. Check equality of all vertices for smoke and standard, including unreachable, using streaming comparison independent of timed outputs. For target disclose whether exhaustive or sampled and how selected. Any mismatch invalidates speed claims.

Measure one live child at a time and simultaneously retained independent siblings. Record pre/post live memory and fresh-process peak RSS using consistent units and methodology for the OS. Include baseline memory, incremental bytes per retained sibling, dropped-state counters and resident allocator caveats. Separate logical shared objects from physical bytes. At least one warm-up plus 5 independent measured process repetitions for standard and smoke. Randomize or rotate method order. Report median and range across process runs, p95 over sufficiently many individual scenarios with counts. Use identical hardware and release flags. Save raw data, versions, commands, seeds, limits and toolchain. Generate tables from saved data with a script. Refuse claims on incomplete or inconsistent inputs.

Predeclared differentiation test: on the standard locally improving cohort, at least 90% of scenarios must improve at least one and no more than 1% of distances for that cohort to qualify. Aim for median paired branch-to-probe time B/C >= 2.0 and at least 50% lower incremental retained memory for C than A for equal retained siblings when measurable. These are project hypotheses, not measured facts or hard-coded outputs. If deep-copy retention is unsafe, use a smaller identical subset for all methods and label it. Missing comparable memory evidence is inconclusive. Profile a miss, attempt focused fixes, rerun all methods with identical parameters and preserve before/after data. Do not exclude bad seeds or alter targets. A correct but slower result is acceptable evidence for a PIVOT verdict. Never trade correctness for speed. A regression on unsupported edits must appear in the report.

### G8 • Release engineering

Provide scripts/verify.py with --profile quick, full, dist and bench. Each mode returns nonzero for missing mandatory inputs or checks, captures commands and real counts, and writes machine-readable evidence. Use subprocess argument arrays, temporary directories and paths with spaces. Include Windows PowerShell and POSIX invocations. Separate errors, failed assertions, unexplained skips and unavailable matrix targets. Quick includes fmt, lint, unit tests and a small example. Full includes workspace tests, doc tests, property campaigns, FFI integration, lifetime/stress checks, mutation controls, benchmark smoke and release-mode regression tests. Dist builds and installs a wheel and a source distribution independently, runs black-box tests and examples outside the checkout, checks metadata, packed files, stubs and an external Cargo consumer. Bench runs smoke and standard with optional target.

Enforce rustfmt --check, clippy with warnings denied on supported feature combinations, cargo test --locked, rustdoc and doctests, Python lint/format, strict type check on the supported Python API consumer, installed-package acceptance, dependency inventory and license review. Check for known dependency advisories with current official tooling where possible. No broad suppressions or unreviewed high-severity findings. Track line coverage with cargo-llvm-cov or equivalent for native core (target >=90% of executable core lines); prioritize actual branch and fallback behavior over arbitrary totals. Never exclude slow paths merely to hit coverage. Record platform constraints. A missing tool is not a passing result.

CI files must cover Ubuntu and Windows on CPython 3.11, 3.12 and 3.13 regular builds, macOS on at least one supported Python, native core checks, wheel import, installed tests and docs examples. Use least-privilege workflows, verified action revisions, locked dependencies and no write tokens, release or publishing job. Test CI logic locally where feasible. Do not claim matrix success without actual runs. Keep the long performance study separate from PR checks. Generate local distribution file checksums, exact build recipe and compatibility matrix. Respect repository license; if none, leave owner licensing decision explicitly pending before publication.

Deliver README with a five-minute first branch, an actual diff, sample output and installed-wheel guidance; docs/semantics.md, docs/algorithms.md with correctness arguments and complexity accounting, docs/extension.md, docs/performance.md with real numbers or explicit gaps, docs/verification.md, FAQ and troubleshooting, CONTRIBUTING.md, SECURITY.md, changelog and release checklist. Avoid excessive scaffolding. Include non-goals, support limits, performance crossover, memory retention and fallbacks. Keep instruction files, benchmarks and private evidence out of the runtime wheel unless genuinely needed.

## 6. Completion rule

The final report in Japanese must separate:
1. Functional completeness G0–G6 including failures blocked by environment.
2. Performance verdict from G7, with matched ratios and adverse cases or an explicit absence of evidence.
3. Distribution readiness G8 for every actually tested platform.
4. Product recommendation GO / PIVOT / NO-GO with evidence. A narrow utility benchmark is not market validation.

Include exact working commands to install locally, run the Tokyo example, run independent tests and reproduce a benchmark. List artifact paths, the most serious remaining limitations and precise next commands where blocked. Never claim arbitrary time travel, fully dynamic performance, public availability or production readiness without proof. Use VERIFIED_LOCAL, PARTIAL or BLOCKED per applicable scope and reserve RELEASE_CANDIDATE_VERIFIED for all mandatory gates with observed CI evidence. No remote action is implied. Start G0 now and continue.
