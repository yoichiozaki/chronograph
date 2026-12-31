# Performance

All numbers on this page were measured on the hardware named in each run header and generated from
saved raw data by `scripts/bench_report.py` (Rust harness), `scripts/bench_python.py --report`
(Python end to end), `scripts/bench_stream.py` (continuous updates) and
`scripts/bench_library.py --report` (algorithm library); nothing is
extrapolated. If a section says "not run", there is no measurement behind it. Since 2026-12-28 these
benchmarks and that of the indexes end with the SHA-256 sums of their raw data, and a report refuses files
that have changed since. Earlier runs have no sums.

Most sections compare Chronograph with itself: an update with a new computation. The same jobs done with other
tools are on [a page of their own](alternatives.md).

## Questions

1. **Storage impact** — is a persistent branch (B) cheaper than an independent adjacency copy (A)
   when every scenario is recomputed from scratch?
2. **Incremental impact** — is advancing an index into a branch (C) faster than recomputing on the
   same persistent branch (B), and where does it lose?
3. **Retention** — how much memory does each retained sibling version cost?
4. **Policies** — what does the opt-in dynamic policy gain on deletions and weight increases, and
   what does it cost where it cannot help?
5. **Analytics indexes (0.3)** — how do strong components, triangles, core numbers and maximum flow
   advanced with `at()` compare with fresh builds, and where do they lose?
6. **Algorithm library (0.3 and 0.5)** — how does `chronograph.algorithms` compare with NetworkX on the
   same graphs, and where is the gap small?
7. **[A continuous stream](#mixed-updates-on-one-history)** — how often does each shortest-path
   policy rebuild, how slow is the slowest one percent, and what happens to memory over hours?

## Findings

Standard profile (50,000 vertices, 300,000 requested edges — the generated graphs have 191,248 to
300,000 logical edges, see [graph sizes](#graph-sizes-of-the-published-runs) — 100 branches × up to
30 edits per cohort: the generator left many `decrease`, `local` and `mixed` scenarios short, see
[edits per scenario](#edits-per-scenario-of-the-published-runs)) with 0.2.0:
run `standard-20261221` (method C with the default `conservative` policy) and
`standard-20261221-dynamic` (method C with `policy="dynamic"`, stream family); Windows 11,
i7-12700K, `x86_64-pc-windows-gnu` toolchain. Ratios are medians of per-scenario pairs over 5
process repetitions (500 pairs per cell); every scenario was compared on all vertices with an
independent oracle (0 mismatches).

1. **Storage (A vs B).** Branching is `O(1)` (1.3–1.5 µs) instead of a deep copy (ring: 2.4–3.3 ms
   for shortest paths, 4.6–4.8 ms for connectivity), and dropping a branch costs 0.06–0.14 ms
   instead of 1.2–2.0 ms. A fresh Dijkstra over the persistent structure is still about 1.5× slower
   than over plain adjacency arrays (ring: 10.8 ms vs 7.0 ms), so per recomputed scenario A and B
   end up close: A/B = 0.84–1.09 on the four connected workloads (grid and hub are the worst),
   while B is 2.9–4.2× faster when the source reaches only 10% of the graph (`components`), because
   A copies everything. For connectivity B is 1.8–2.7× faster than A.
2. **Incremental updates (B vs C), default policy.** When edits improve nothing or at most 1% of
   the distances, advancing the index is 9.8–220× faster than recomputing on the same branch
   (`nonimproving` 9.8–79×, `local` 11.7–220×; the 220× of `chain` `local` was measured on
   scenarios of 16–26 edits, median 21, not 30); connectivity insertions 22–29×. Halving random
   weights (`decrease`) is 9.9–71× faster except on `chain`, but that ratio is the median over the
   whole cohort, not over its small changes: the median scenario changes 0.002–0.26% of the
   distances, yet 10 (`hub`), 40 (`ring`) and 140 (`grid`) of the 500 scenarios change more than
   1%, up to 5.9%, 21% and 43%. A global improvement is still faster incrementally on `ring`
   (1.36×, 72% of the distances change), `components` (2.0×) and `hub` (4.9×). The losses are
   equally real: when one edit improves almost every distance (`chain` global and decrease, `grid`
   global; a median of 97–100% of the distances change) the update is 1.1–1.2× slower than a fresh
   build (B/C = 0.81–0.91, up from 0.43–0.63 in 0.1 thanks to the dense working array). These runs
   predate [decision 59](decisions.md) (issue #5): such an update now switches to the dense array
   after a bounded number of label writes and finishes in the fresh build's own loop, doing the
   same counted work as before (the same relaxations, heap operations and changed labels) at the
   build's cost per operation, and breaks even with a fresh build (item 10). Deletions
   and weight increases are rebuilds under the default policy: the `delete` cohorts of shortest
   paths and connectivity measure B/C = 0.99–1.04, no gain and no measurable penalty.
3. **Dynamic policy.** With `policy="dynamic"` deletions are repaired incrementally: the `delete`
   cohorts become 55–69× faster than a fresh build on `ring`, `grid` and `hub` and 9.4× on
   `components`; `mixed` histories (a weight increase in about half of the scenarios) 5.4–65×
   instead of 1.2–53×; connectivity deletions 1.9–17.6× instead of about 1.0×. The policy's bound
   shows on `chain`, where removing a tree arc detaches most of the graph: 485 of 500 scenarios
   exceed the half-of-the-labels limit and rebuild after the bounded region search, which makes them
   0.88× of a fresh build (12% slower) instead of 0.99×. The shortest-path cohorts without removals
   or increases stay within ±5% of the default-policy run (C medians and paired B/C ratios). The
   connectivity insertions moved more between the two runs: C medians by −8% to +2% (`chain`
   126 → 116 µs) and paired B/C ratios by −10.5% to +2% (`components` 26.39× → 23.62×), while the
   fresh builds B, which do not depend on the policy, moved by −15% to +2% (`components`
   3,505 → 2,985 µs). Over the whole workflow (setup plus all six cohorts), C with
   the dynamic policy finishes 3.7–13.8× faster than A on `ring`, `grid`, `components` and `hub`
   (1.54× on `chain`; 2.1–8.2× and 1.45× with the default policy) and 6.7–21× for connectivity
   (4.0–5.7×). These workflow totals predate matched materialization (see item 5).
4. **Retention.** Each additional retained sibling costs C far less than an adjacency copy: with all
   100 siblings of a cohort alive, one sibling adds 99.6–734.6 KiB of live heap for C on average
   versus 6.0–6.1 MiB for A (88–98% less; both figures include about 2–3 KB of the harness's own
   records per sibling, see [memory](#methodology)); peak RSS 74–155 MiB versus 714–735 MiB (shortest paths).
   The base version is the other way round: for directed graphs the persistent structure needs
   1.9–2.0× the live heap of plain adjacency arrays (14.3–15.1 MiB vs 7.4–7.6 MiB), for undirected
   graphs 1.0–1.2×. The per-sibling averages, measured with 100 live siblings, do not show how many
   retained versions it takes to make up that premium, and that point was not measured. With one
   live branch at a time (stream family, directed `ring`), A stayed below C: its live heap peaked at
   35.2 MiB during the first cohort, less than the 35.6 MiB C held after setup before any branch
   (both counts include the same 20.6 MiB of generated input). These runs predate the storage
   layout of [decision 63](decisions.md) (node-trie leaves of 8 entries, long buckets in shared
   blocks), which cuts the graph storage a retained branch adds, measured on its own with
   [`chronograph-bench storage`](#methodology); item 10 gives the 0.4.0 figures.
5. **Ingestion and the whole workflow.** Bulk ingestion into the persistent structure is 1.8–2.0×
   faster than in 0.1 (directed ring: 93.7 → 46.9 ms) but still 8–12× slower than building adjacency
   arrays for directed graphs (42–59 ms vs 5.0–5.4 ms) and 3.9–4.4× for undirected graphs.
   Including that one-time setup and all six cohorts (600 scenarios, adverse ones included), C
   finishes 2.1–8.2× faster than A on `ring`, `grid`, `hub` and `components` and 1.45× on `chain`
   (1.02× in 0.1); it recovers its extra setup after 5–11 scenarios (15–22, and 218 on `chain`, in
   0.1). These totals were measured before every method materialized the same output (see the
   timed phases in the [methodology](#methodology)), so they are not like-for-like in either
   direction: in shortest paths B and C built the full list of changed distances (up to 2.1 ms per
   scenario on `ring`) while A only counted them (about 27 µs); in connectivity A compared all its
   labels (about 14 µs) while B and C read only the component count, and listing every changed
   component label will cost B and C a pass over all components that these totals do not include.
   The [0.5 release checks](#release-checks-for-05) measure the same output for every method.
6. **Python, end to end.** Through the installed wheel on the same plans (ring), a branch plus
   probes costs 10.5 ms with a fresh index (B) and 0.14–0.15 ms incrementally (C: local edits, and
   with the dynamic policy also deletions), against 443–461 ms for `networkx` 3.7 (`graph.copy()`
   plus `single_source_dijkstra_path_length`, which computes distances only) — 43× and 2,900× on
   the matched first 10 scenarios per cohort. Ingesting through Python takes 98 ms (142–145 ms in
   0.1) versus 264 ms for NetworkX.
7. **Scale.** At 1,000,000 vertices and 10,000,000 arcs, on all five workloads (0.5, 10 branches × 100
   edits per cohort, 5 repetitions, sampled verification), local edits were 67× (`components`) to 1,650×
   (`chain`) faster incrementally, and connectivity insertions 109–330×. A global improvement was 6.1×
   faster where it touches 18% of the distances (`hub`), 2.5× at 48% (`ring`) and no faster at 95% and
   more; deletions broke even under the default policy (0.91–1.12×). A retained sibling cost 0.7–13 MiB
   (C) versus 183 MiB (A). See the [target section](#target-profile-a-million-vertices).

8. **Analytics indexes (0.3).** On the standard profile with 30-edit branches, advancing an index
   was 177–957× faster than a fresh build for triangles, 17.6–88.8× for core numbers, up to
   38,578× for maximum-flow insertions proved by cut reuse, 482–713× for strong-component
   insertions on three workloads and 2.4–850× for their deletions on four. Four cells are slower
   than a fresh build, all measured: strong components when insertions close cycles through much
   of the graph (0.66–0.77×) or a deletion cuts a ring (0.64×), and flow insertions that connect a
   source and sink that were disconnected (0.89×). See
   [Analytics indexes (0.3)](#analytics-indexes-03). Those four cells were addressed afterwards
   (issue #8); item 10 and the [0.4.0 index runs](#040-index-runs) give the result.
9. **Algorithm library (0.3).** On 22 functions with NetworkX 3.7 counterparts (graphs of 200 to
   20,000 nodes and up to 80,000 edges), `chronograph.algorithms` returned the same results
   (equal, within `1e-9`, or equally valid) 3.1–152× faster; the smallest gaps are maximal cliques
   (3.1×, large outputs) and Weisfeiler–Lehman hashing (3.6×, BLAKE2b on both sides). See
   [Algorithm library against NetworkX](#algorithm-library-against-networkx-03).

10. **0.4.0 (issues #5, #8 and #11), before and after on the same day.** The
   [0.4.0 runs](#040-runs-after-issues-5-8-and-11) repeat the standard profile on the code before
   and after that work (commits `ec08577` and `58a0011`); method A moved by 1.00–1.01× (geometric
   means). Near-global shortest-path updates now break even with a fresh build: B/C `chain` global
   0.80 → 1.01×, `chain` decrease 0.91 → 1.08×, `grid` global 0.87 → 0.99× (dynamic policy:
   0.80 → 1.01×, 0.91 → 1.09×, 0.85 → 0.99×). Over the 30 shortest-path cells C is 8% faster
   (geometric mean; 11% with the dynamic policy), per cell from 26% faster to 9% slower (28% faster
   to 10% slower with the dynamic policy): local
   edits got slower on `chain` (46.9 → 51.1 µs), `components` (5%) and `hub` (4.5%) and faster on
   `grid` and `ring` (9–13%). A retained sibling of C costs 3.5% (`chain`, where the index's labels
   dominate) to 41% (`hub`) less memory for shortest paths and 11.5–20% less for connectivity; the
   graph storage a retained branch adds, counted exactly with `chronograph-bench storage`, is
   46–50% smaller on the four other workloads and 59–72% smaller on `hub` (30- and 100-edit
   branches, both kinds). The price: the base version holds 0.7–1.2% more live bytes, ingestion
   takes −4% to +9% (median +3.7%) and fresh builds 2–5% (geometric means of B) longer, and
   updates that visit many nodes slow down, core numbers by 6–53%, because the node trie's
   8-entry leaves spread neighbouring nodes over four times as many allocations
   ([decision 63](decisions.md)). Three of the four slower analytics-index cells of 0.3 now match
   or beat a fresh build (strong components: `ring` deletions 0.63 → 4.33×, `components`
   insertions 0.75 → 77.9×; zero-flow insertions 0.92 → 0.99×), and `chain` insertions rebuild
   sooner (0.65 → 0.95×). The [0.4.0 index runs](#040-index-runs) also measure the new spanning
   forest and dominator trees.

11. **0.5, against 0.4.0 in the same night.** Shortest paths and connectivity take what they took
   (geometric means 0.98–1.01 for B and C, where method A drifted by 0.97). Of the analytics indexes,
   updates take 0.87 (maximum flow) to 1.18 times as long (triangles) and fresh builds 0.99 to 1.12 times;
   the speedups changed by −20% to +11%, and one doubled. See [0.5 against 0.4.0](#05-against-040).

12. **0.5, three hours of [mixed updates](#mixed-updates-on-one-history).** With a deletion or
   weight increase every other edit on average, `dynamic` cut p99 from 3,666 to 24 µs. It rebuilt
   54 times in 6,152,000 updates. See also the [branch runs](#release-checks-for-05) and
   [22 functions against NetworkX](#algorithm-library-against-networkx-05).

All predeclared tests pass on smoke, standard (every run) and the reduced target runs. The first
standard run of 0.1 (`standard-20261220`) exposed the slow recomputation path; the fix is described
in [decision 16](decisions.md) and the before/after tables below keep both comparisons.

**Run hygiene.** `standard-20261221` and `standard-20261221-dynamic` ran back to back with no
builds or tests of this project on the host. *Correction (2026-12-22):* an unrelated Node.js test
process of another project, started on 2026-12-20 at 12:56 and found still running on 2026-12-22,
kept one of the 20 hardware threads busy during those runs, the 0.3 index runs and the 0.4.0 runs;
it was left alone because it was not this project's, and the before/after pairs of 0.4.0 ran under
the same condition. Method A, which does not use the library, changed by 0.96–1.04×
between `standard-20261220-opt` and `standard-20261221` (geometric means 0.99–1.00×), which bounds
the run-to-run drift of the 0.1 → 0.2 comparison. In `standard-20261220-opt`, 17 measured
processes ran 1.5–2.5× longer in wall time while the host compiled tests (connectivity repetition 1
for all methods and `sssp/ring/stream/C` repetition 2); they remain in the data, and the [min–max]
ranges show them.

## Methodology

- **Harness**: `crates/chronograph-bench` (release build: `lto = "thin"`; `codegen-units` changed
  from 1 to 4 in [decision 113](decisions.md); see the run headers), one
  method per process, driven by `scripts/bench.py` (1 warm-up + 5 measured process repetitions,
  method order rotated per repetition). Reports: `scripts/bench_report.py`; raw JSON, manifests
  (environment, commands, seeds, limits, toolchain, source fingerprint) and reports stay under the
  ignored `build/bench/<run-id>/`. Before any table is produced the report checks that every
  document belongs to its slot (profile, kind, workload, family, method, repetition, seed, policy)
  and that all methods and repetitions measured the same plan: raw data of schema 2 carries a
  fingerprint of the generated graph, probes and edits (`plan_digest`) and of every scenario
  (`scenario_digest`); for the schema-1 runs quoted on this page the report compares each
  scenario's edit and commit counts and the oracle's view of it (improved and changed distances,
  component counts) across all documents. `--compare` refuses runs that differ in seeds, flags,
  machine, generator or plans. A run ends with the SHA-256 sums of its manifest and raw data
  (`SHA256SUMS`), and a report refuses a file that has another one. It also refuses, in runs without
  sums as well, times, sizes and counts that no process can have measured, and raw data that contradict
  themselves: branch→probe is the sum of its phases, the affected fraction the share of the changed
  distances, and the bytes per retained sibling a share of the bytes that all of them held.
- **Generator** (seed 20261220): five workloads — `ring` (ring + random
  shortcuts), `grid` (directed grid + local arcs), `components` (ten components; the source reaches
  10%), `hub` (hub ring with spokes and spoke–spoke arcs) and `chain` (weighted chain whose extra
  arcs are never shortcuts). IDs are `v` + 7 digits, so ID order equals numeric order for every
  method. Every result records its generator version, and `--generator` selects it. The 0.2 and
  0.4.0 comparisons used `gen-v1/splitmix64`, which drew 2% more raw edges than requested and
  then only removed self-loops and duplicates, so several workloads have fewer logical edges than
  the profile requests (undirected grids collapse both orientations of every lattice edge); the
  table below lists the actual counts, which every report now prints. The default
  `gen-v2/splitmix64`, used for the 0.5 target and release checks, keeps drawing distinct non-loop
  edges until the requested count is reached. A seed reproduces graphs and plans only within one version.
- **Profiles** (requested sizes): smoke 1,000 vertices / 5,000 logical edges / 10 siblings × 5
  edits; standard 50,000 / 300,000 / 100 × 30; target 1,000,000 / 10,000,000 / 1,000 × 100
  (stretch).


- **Cohorts** (each scenario is a branch of the same baseline): `nonimproving` (insertions that
  cannot shorten anything), `local` (each edit lowers one distance by one where the improvement
  region — vertices reachable over tight arcs — is at most 1% of the graph divided by the number of
  edits), `global` (one zero-cost shortcut from the source into a large subtree), `decrease` (halve
  random weights), `delete` (remove random edges, the first on the shortest-path tree) and `mixed`
  (three commits: local improvements, non-improving insertions, decreases, and with probability ½ one
  weight increase, with a third of the edits each; a branch of one or two edits has only the first
  one or two of them). Connectivity uses undirected versions of the same workloads with `insert` and
  `delete` cohorts. The realized affected fraction of every scenario is measured, not assumed.
- **Methods**: **A** conventional independent copy of `Vec<Vec<(u32, u64)>>` adjacency lists +
  binary-heap Dijkstra (or BFS components) over integer IDs; **B** persistent branch + fresh index
  build; **C** persistent branch + incremental `at()` (with true rebuilds where required); **D**
  NetworkX (Python end-to-end only).
- **Timed phases per scenario**: branch (A: deep copy), edits, commit(s), index (Dijkstra / build /
  `at`), 64 probe queries, materialization, drop. *branch→probe* = branch + edits + commits + index +
  probes. Materialization produces the same list for every method: each vertex whose distance (or
  canonical component label, the smallest member index) differs from the base version, with both
  values (A scans its arrays, B and C call `ShortestPaths::diff` or list `Components::components()`);
  with verification on, the list is compared with the oracle outside the timed blocks. In the
  earlier runs marked **not matched**, A only counted the changed distances or labels, B and C built the
  shortest-path diff but only read the component count, so their materialize column and complete-
  workflow totals are labelled as not matched (branch→probe is unaffected). Timed blocks contain no
  I/O; results are consumed through `black_box`.
- **Verification**: every scenario of smoke and standard is compared on **all vertices** (unreachable
  included) with an independent oracle (CSR + ordered-set Dijkstra; union-find for connectivity)
  outside the timed blocks. Any mismatch makes `bench_report.py` refuse to produce tables, and so
  does a record without its oracle result, a record compared on fewer vertices than its mode
  promises, or a run without verification (`--verify none` is for the memory pilot and
  diagnostics only). The target profile may verify a seeded sample of 2,000 vertex draws per
  scenario, which its report states.
- **Memory**: a counting global allocator in the benchmark binary reports live bytes (requested
  sizes) before/after setup, the peak during each cohort, bytes per retained sibling (retain family:
  all siblings of a cohort kept alive; an average marginal cost, not the footprint of the base
  plus one sibling) and bytes left after dropping them. Peak RSS of every process
  is read from the OS by the runner. Live bytes and RSS are different quantities. Bytes per retained
  sibling are what dropping only the retained siblings frees while the harness's per-scenario
  records stay allocated, so record sizes do not enter them; the records (size of a copy), the
  handle vector and what stays allocated after the drop are reported separately. The 0.2 runs
  used the earlier accounting, which divided all growth during the cohort by the sibling
  count: their bytes per sibling and bytes left after drop include the records allocated with each
  scenario, 2,156–3,408 bytes per sibling (the difference between the reported value and what
  dropping the siblings freed, read from the raw data of the smoke, standard and target runs). The
  raw data's `process_live_peak` is the high-water mark of the whole process (setup and every
  cohort); in the 0.2 runs it was read from a counter reset at every cohort and covered only
  the last one (150 of 360 standard and 42 of 360 smoke documents report a value below one of
  their cohort peaks). It is not quoted on this page; reports now refuse new raw data whose process
  peak is below a phase peak.
- **Graph storage per retained branch** (`chronograph-bench storage`, no index): every branch of a
  cohort stays alive, and the bytes each one adds are split by `Snapshot::storage_footprint` into
  node-trie branches and leaves, adjacency buckets (arrays, block lists and blocks), attribute
  storage and history (version metadata and change sets). The counting allocator's bytes per
  retained branch are reported beside the footprint, and the difference (`other_bytes`, the
  snapshot objects: 184 bytes per branch on every workload) shows any allocation the footprint
  misses. Per scenario the record holds the copy-on-write counters (trie nodes copied, buckets
  rebuilt, entries written), so per-edit costs can be read too; `--edits` sets the branch size
  (30 and 100 edits on the standard graphs for [decision 63](decisions.md)). These are requested
  byte counts, not timings: they repeat exactly from run to run, so builds can be compared on a
  busy host, and the base version's live bytes after ingestion are reported as well.
- **Resource limits**: before measuring, `scripts/bench.py` pilots every kind × workload × method
  with 3 retained siblings of every cohort and estimates each process's peak for the requested
  number of siblings (the profile's count, or `--scenarios`) with a 25% margin. The retain family
  is limited to one common sibling count for all methods and workloads of a kind when the estimate
  exceeds `--memory-share` (default 0.5) of the available memory — the smallest of available
  physical memory, a container (cgroup) limit and the process limits — and the run is refused, with
  the reason and the command for a larger host, when the base process alone or a single retained
  sibling would not fit. The 0.2 runs were planned by an earlier pilot that
  estimated against 3 siblings instead of the requested count; none of them was limited (their
  manifests record no retain limit), so they retained every requested sibling.
- **One-time vs per-scenario**: ingestion and the first index are reported separately from
  per-scenario costs.
- **Policy**: method C advances with the default `conservative` policy unless a run header says
  `policy dynamic` (`scripts/bench.py --policy dynamic`, stream family). Methods A and B do not
  depend on the policy and are measured again in every run.

#### Graph sizes of the published runs

Logical edges (after removing self-loops and duplicates) of the `gen-v1` graphs, read from the raw
data of `smoke-20261221` and `standard-20261221` (the same graphs as `standard-20261220`,
`standard-20261220-opt`, `standard-20261221-dynamic`, the Python and the analytics index runs of
the same profile and seed); `target-20261221` (ring, directed) has 10,000,000.

| Workload | smoke, directed | smoke, undirected | standard, directed | standard, undirected |
|---|---:|---:|---:|---:|
| ring | 4,948 | 4,948 | 300,000 | 300,000 |
| grid | 4,971 | 3,021 | 292,884 | 191,248 |
| components | 4,924 | 4,801 | 300,000 | 300,000 |
| hub | 5,000 | 4,090 | 300,000 | 256,035 |
| chain | 4,840 | 4,840 | 290,000 | 290,000 |

Directed graphs serve shortest paths, strong components and flows; undirected graphs serve
connectivity, triangles and core numbers.

#### Edits per scenario of the published runs

`gen-v1` drew each edit once and dropped a draw that found no candidate (a local improvement
outside the eligible region, a weight of 1 that cannot be halved or lowered), so these SSSP
cohorts of the published runs are not fixed-size. Counts per scenario, read from the raw data of
`standard-20261221` (the same plans as the other `gen-v1` standard runs) and `smoke-20261221`:

| Workload | Cohort | standard: scenarios below 30 | edits (median) | smoke: scenarios below 5 | edits (median) |
|---|---|---:|---|---:|---|
| ring | decrease | 41 of 100 | 27–30 (30) | 4 of 10 | 4–5 (5) |
| ring | mixed | 9 of 100 | 29–30 (30) | 0 of 10 | 5 |
| grid | decrease | 87 of 100 | 23–30 (28) | 5 of 10 | 4–5 (4.5) |
| grid | mixed | 50 of 100 | 27–30 (29.5) | 1 of 10 | 4–5 (5) |
| components | decrease | 39 of 100 | 26–30 (30) | 0 of 10 | 5 |
| components | mixed | 13 of 100 | 28–30 (30) | 2 of 10 | 4–5 (5) |
| hub | decrease | 34 of 100 | 27–30 (30) | 0 of 10 | 5 |
| hub | mixed | 14 of 100 | 28–30 (30) | 1 of 10 | 4–5 (5) |
| chain | decrease | 86 of 100 | 24–30 (28) | 1 of 10 | 4–5 (5) |
| chain | local | 100 of 100 | 16–26 (21) | 4 of 10 | 4–5 (5) |
| chain | mixed | 97 of 100 | 22–30 (27) | 1 of 10 | 4–5 (5) |

Every other cohort had the full count, and so did every connectivity scenario (which the
analytics index runs reuse). In `target-20261221`, 3 of 10 `decrease` scenarios had 98–99 edits
and 1 of 10 `mixed` scenarios 99 instead of 100. Every report now lists such shortfalls. The
default `gen-v2` draws each edit up to 64 times and reports a scenario that still falls short as
infeasible at the requested size; on the standard profile it fills every scenario of every cohort.

Hypotheses declared before measuring (not facts): on the standard `local` cohort at least 90% of
scenarios improve at least one and at most 1% of distances; median paired branch→probe B/C ≥ 2.0;
C needs at least 50% less retained memory per sibling than A.

## Mixed updates on one history

The branch measurements start each scenario at the same base. Here the result of each update is
the starting point of the next. `scripts/bench_stream.py` uses the directed road network of the
[comparison with other tools](alternatives.md#a-stream-of-changes): a shuffled cycle and random
arcs, with initial weights from 1 to 999 (seed 7). In each window the driver draws changes with
seed 13, continuing the same random sequence across windows. It takes equal numbers of additions,
removals, weight increases and decreases in random order, skipping unchanged weights. The edge
count returns to its starting value at each boundary, not the graph.

- Two processes stay alive on one host. They take turns processing the **same** window at full
  speed, alternating which goes first. Wall time is for the pair, including verification and
  waiting, not that much CPU time for each. Neither policy gets a shorter stream.
- One timed operation is a Python edit, `commit`, `index.at` and one `distance_to` from `n0` to
  the middle node by number. Percentiles use nearest ranks over the individual times rounded up
  to microseconds. Timed edits/s divides the count by the sum of the unrounded times. It excludes
  queuing, input generation, reading the counters, verification and cutting history.
- Each worker drops earlier history with [`without_history`](semantics.md#endless-histories-without_history)
  at the end of each window, moving its existing index across the cut. The cut includes replacing
  the workspace. Resident memory is for each worker after its initial build and after each cut
  and garbage collection, before reading all distances. This is **not** peak memory, live heap
  or the cost of keeping every version. The driver holds the oracle and writes the samples.
- The driver compares the two answers after **every edit**. At each boundary it also compares
  both maps of reachable vertices and their distances with NetworkX Dijkstra on a separate
  graph. A missing or extra vertex is a mismatch too. This is not an independent check of every
  intermediate map. A mismatch stops the run before it writes a table.

<!-- BENCH stream:START -->
2026-12-31 UTC, `c001ccc118a675a952e74969dd59b0fec601f97e`, Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, AMD EPYC 9V45 96-Core Processor, CPython 3.13.18, Chronograph 0.5.0, NetworkX 3.7.

20,000 vertices, 120,000 directed edges at each boundary. 10,801.126 s for both policies and checks: 3,076 windows of 2,000 edits, 6,152,000 updates per policy. All probes agreed; all distances agreed with NetworkX at every window boundary.

| Policy | p50 us | p95 us | p99 us | Timed edits/s | Rebuilds | Reasons | RSS MiB, start / end / highest sample | Longest cut, ms |
|---|---:|---:|---:|---:|---:|---|---:|---:|
| `conservative` | 2,976 | 3,392 | 3,666 | 597 | 3,076,000 (50.0000%) | 1,538,000 increase, 1,538,000 removal | 65.4 / 66.7 / 67.1 | 0.90 |
| `dynamic` | 5 | 9 | 24 | 175,672 | 54 (0.0009%) | 54 over half | 65.5 / 66.9 / 67.3 | 0.51 |

First window, then one at each half hour and the last. The p99 is for that window alone.

| Elapsed s | Window | Conservative p99 us | RSS MiB | Dynamic p99 us | RSS MiB |
|---:|---:|---:|---:|---:|---:|
| 3.2 | 1 | 3,197 | 65.9 | 22 | 66.1 |
| 1,801.2 | 519 | 3,569 | 67.1 | 75 | 67.3 |
| 3,602.1 | 1,032 | 3,647 | 67.1 | 28 | 67.3 |
| 5,400.6 | 1,534 | 3,545 | 67.1 | 24 | 67.3 |
| 7,201.4 | 2,050 | 3,379 | 67.1 | 19 | 67.3 |
| 9,002.8 | 2,565 | 3,867 | 67.1 | 19 | 67.3 |
| 10,801.1 | 3,076 | 4,055 | 66.7 | 25 | 66.9 |

<!-- BENCH stream:END -->

**Which policy to use.** In [this run](https://github.com/yoichiozaki/chronograph/actions/runs/52903904772)
the default rebuilt for every removal and increase. Use `policy="dynamic"` for a stream like
this one: most changes leave most shortest paths intact. It [rebuilds](semantics.md#advancing-an-index-attarget-and-update-policies)
when more than half the reachable labels depend on the affected arcs. On a chain that can
happen often, and looking for the affected region **before** rebuilding costs extra (finding 3).

The p99 is not a deadline: 532 dynamic updates took at least 1 ms, the slowest 8.68 ms
(`dynamic.ns` in `windows.jsonl`). The pair including verification processed 570 changes/s,
not the 175,672/s of the dynamic worker's timed operations alone. With history cut every
2,000 edits, both workers ended within 1.4 MiB of their starting samples. This says nothing
about a workload that keeps the old versions or introduces new node names.

## Results

### Release checks for 0.5

[Run 52903904827](https://github.com/yoichiozaki/chronograph/actions/runs/52903904827)
measured `c001ccc1` on a shared GitHub runner. Smoke and standard each ran 360 processes,
including warm-ups. Every vertex and every materialized change agreed with the oracle, and
all 11 predeclared tests passed in each profile. No cohort was shortened. Compare methods
**within** a run: the older Windows runs used different hardware and different plans.

On standard, the default policy was 14.1–236 times as fast as a fresh shortest-path index on
local changes, but only 0.99–1.01 times as fast on deletions. Its retained branches used
88.6–99.0% fewer bytes than adjacency copies. Including setup, all six cohorts, the same
output and dropping each branch, it was 1.08–3.81 times as fast as copying and recomputing.
The extra setup cost took 16 to 116 scenarios to recover. The worst paired result against a
fresh index was a connectivity deletion on `components` (0.95 times as fast); on smoke it
was a global distance improvement on `grid` (0.89). See the adverse cases in each report.

<!-- BENCH standard-0.5:START -->
### Run `standard-bench-20261231T045634Z` — profile `standard`, method C policy `conservative`

- Platform: Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, AMD EPYC 9V74 80-Core Processor, 4 logical CPUs; toolchain: default host toolchain from rust-toolchain.toml; generator `gen-v2/splitmix64`, seed 20261220; release profile: codegen-units=4, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Logical edges of the generated graphs (requested 300,000): shortest paths (directed): ring 300,000, grid 300,000, components 300,000, hub 300,000, chain 300,000; connectivity (undirected): ring 300,000, grid 300,000, components 300,000, hub 300,000, chain 300,000.
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: every vertex of every scenario (unreachable included) compared with an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: ru_maxrss from wait4() of the child (macOS bytes, Linux KiB*1024).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries; materialize = the list of vertices whose distance or canonical component label changed against the base version, with both values; the same list for every method, compared with the oracle outside timed blocks.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 117.73 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 112.27 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 14.09 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 92.56 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 235.88 over 500 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 710.6 KiB vs A 6.1 MiB (88.6% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 64.0 KiB vs A 6.1 MiB (99.0% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 303.3 KiB vs A 6.1 MiB (95.1% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 242.4 KiB vs A 6.1 MiB (96.1% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 274.2 KiB vs A 6.1 MiB (95.6% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.114% / 23.754% | 9,701 [9,584–9,800] | 18,983 [17,921–18,995] | 137 [121–176] | 314 (500) | incremental 500 | 127.17× | 0.52× |
| ring | delete | 0.040% / 10.178% | 9,711 [9,430–9,765] | 18,725 [18,305–19,594] | 19,112 [16,104–19,294] | 20,008 (500) | rebuild 500 | 1.01× | 0.51× |
| ring | global | 68.766% / 92.304% | 10,361 [10,124–10,424] | 19,133 [17,943–19,881] | 12,360 [12,086–12,868] | 15,887 (500) | incremental 500 | 1.55× | 0.54× |
| ring | local | 0.195% / 0.364% | 9,607 [9,308–9,774] | 18,745 [17,712–19,415] | 155 [142–180] | 215 (500) | incremental 500 | 117.73× | 0.51× |
| ring | mixed | 0.076% / 0.584% | 9,785 [9,419–9,952] | 19,060 [17,414–19,473] | 18,013 [15,009–18,532] | 19,849 (500) | incremental 240, rebuild 260 | 1.22× | 0.51× |
| ring | nonimproving | 0.000% / 0.000% | 9,587 [9,215–9,650] | 18,950 [16,992–19,441] | 125 [102–139] | 153 (500) | incremental 500 | 140.86× | 0.51× |
| grid | decrease | 0.343% / 19.412% | 6,758 [6,661–6,776] | 15,800 [12,911–16,136] | 153 [136–164] | 2,244 (500) | incremental 500 | 97.43× | 0.43× |
| grid | delete | 0.059% / 17.800% | 6,693 [6,611–6,799] | 15,737 [13,729–16,191] | 15,493 [14,466–15,811] | 16,199 (500) | rebuild 500 | 1.01× | 0.43× |
| grid | global | 97.966% / 99.992% | 6,878 [6,784–6,965] | 16,092 [15,115–16,099] | 15,972 [14,749–16,148] | 16,762 (500) | incremental 500 | 1.00× | 0.44× |
| grid | local | 0.196% / 0.268% | 6,692 [6,626–6,712] | 15,902 [12,097–15,973] | 138 [116–142] | 166 (500) | incremental 500 | 112.27× | 0.43× |
| grid | mixed | 0.086% / 3.778% | 6,757 [6,631–6,794] | 15,720 [13,758–16,145] | 14,338 [12,952–15,259] | 16,050 (500) | incremental 210, rebuild 290 | 1.11× | 0.43× |
| grid | nonimproving | 0.000% / 0.000% | 6,628 [6,572–6,673] | 15,732 [12,079–15,998] | 100 [78.5–112] | 134 (500) | incremental 500 | 151.12× | 0.43× |
| components | decrease | 0.000% / 0.126% | 1,618 [1,601–1,629] | 1,104 [1,082–1,186] | 75.0 [68.6–81.9] | 90.0 (500) | incremental 500 | 15.27× | 1.46× |
| components | delete | 0.008% / 2.484% | 1,629 [1,612–1,643] | 1,115 [1,087–1,187] | 1,175 [1,087–1,189] | 1,360 (500) | rebuild 500 | 0.99× | 1.46× |
| components | global | 3.694% / 4.860% | 1,649 [1,612–1,661] | 1,107 [1,087–1,147] | 568 [524–613] | 726 (500) | incremental 500 | 1.99× | 1.47× |
| components | local | 0.188% / 0.284% | 1,602 [1,586–1,607] | 1,070 [1,051–1,109] | 78.7 [67.5–88.4] | 97.7 (500) | incremental 500 | 14.09× | 1.48× |
| components | mixed | 0.064% / 0.122% | 1,651 [1,630–1,663] | 1,090 [1,084–1,151] | 92.4 [88.4–98.1] | 1,372 (500) | incremental 280, rebuild 220 | 11.97× | 1.50× |
| components | nonimproving | 0.000% / 0.000% | 1,579 [1,569–1,598] | 1,108 [1,085–1,193] | 70.1 [67.3–74.2] | 84.5 (500) | incremental 500 | 15.96× | 1.42× |
| hub | decrease | 0.014% / 5.856% | 8,577 [8,516–8,791] | 17,331 [14,505–17,481] | 128 [118–157] | 248 (500) | incremental 500 | 122.82× | 0.52× |
| hub | delete | 0.012% / 1.822% | 8,744 [8,536–8,920] | 17,380 [14,498–17,550] | 17,743 [14,564–18,363] | 19,692 (500) | rebuild 500 | 0.99× | 0.52× |
| hub | global | 10.122% / 56.216% | 8,698 [8,694–8,900] | 17,614 [14,882–17,807] | 2,306 [1,995–2,585] | 7,996 (500) | incremental 500 | 7.31× | 0.54× |
| hub | local | 0.064% / 0.072% | 8,626 [8,488–8,667] | 15,514 [14,429–17,637] | 159 [143–222] | 242 (500) | incremental 500 | 92.56× | 0.55× |
| hub | mixed | 0.024% / 0.032% | 8,609 [8,485–8,902] | 16,780 [14,586–17,625] | 188 [151–194] | 18,532 (500) | incremental 285, rebuild 215 | 87.66× | 0.53× |
| hub | nonimproving | 0.000% / 0.000% | 8,695 [8,491–8,736] | 16,255 [14,283–17,489] | 106 [85.9–126] | 148 (500) | incremental 500 | 156.92× | 0.56× |
| chain | decrease | 97.086% / 99.886% | 10,995 [10,911–11,018] | 12,316 [12,271–12,404] | 11,370 [11,283–11,382] | 12,278 (500) | incremental 500 | 1.09× | 0.89× |
| chain | delete | 90.345% / 99.934% | 10,973 [10,920–11,026] | 12,335 [12,230–12,356] | 12,331 [12,264–13,299] | 13,356 (500) | rebuild 500 | 1.00× | 0.89× |
| chain | global | 99.674% / 99.996% | 11,238 [11,191–11,286] | 12,468 [12,454–12,582] | 12,431 [12,373–12,450] | 12,694 (500) | incremental 500 | 1.01× | 0.90× |
| chain | local | 0.032% / 0.032% | 10,885 [10,865–10,932] | 12,293 [12,241–12,309] | 54.0 [39.1–58.9] | 68.6 (500) | incremental 500 | 235.88× | 0.89× |
| chain | mixed | 32.830% / 99.562% | 11,132 [11,032–11,164] | 12,356 [12,296–12,432] | 2,745 [2,685–2,811] | 12,743 (500) | incremental 265, rebuild 235 | 4.51× | 0.90× |
| chain | nonimproving | 0.000% / 0.000% | 11,148 [11,126–11,195] | 12,496 [12,438–12,522] | 91.6 [77.8–103] | 114 (500) | incremental 500 | 139.03× | 0.89× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 4,972 [4,127–5,443] | 4,803 [3,565–5,133] | 4,683 [3,655–5,150] | 5,721 (500) | rebuild 500 | 0.99× | 1.09× |
| ring | insert | n/a | 5,269 [4,176–5,599] | 4,823 [3,540–5,183] | 122 [83.0–129] | 151 (500) | incremental 500 | 41.93× | 1.10× |
| grid | delete | n/a | 3,419 [3,194–3,689] | 3,493 [2,826–3,632] | 3,212 [2,953–3,565] | 3,877 (500) | rebuild 500 | 1.02× | 1.03× |
| grid | insert | n/a | 3,909 [3,639–4,281] | 4,297 [3,939–4,439] | 117 [78.5–122] | 141 (500) | incremental 500 | 39.71× | 0.95× |
| components | delete | n/a | 5,864 [4,746–6,169] | 4,397 [3,535–4,805] | 4,305 [3,677–5,196] | 5,585 (500) | rebuild 500 | 0.95× | 1.35× |
| components | insert | n/a | 5,790 [4,746–6,830] | 5,147 [4,004–5,422] | 130 [117–141] | 173 (500) | incremental 500 | 37.44× | 1.17× |
| hub | delete | n/a | 7,043 [6,308–7,219] | 5,654 [4,837–6,327] | 5,792 [4,280–6,238] | 7,222 (500) | rebuild 500 | 1.01× | 1.23× |
| hub | insert | n/a | 6,506 [5,302–7,311] | 5,895 [4,895–6,253] | 116 [86.5–135] | 154 (500) | incremental 500 | 49.79× | 1.12× |
| chain | delete | n/a | 3,292 [3,109–3,321] | 2,723 [2,610–2,769] | 2,721 [2,428–2,773] | 2,832 (500) | rebuild 500 | 1.00× | 1.21× |
| chain | insert | n/a | 3,580 [3,314–3,693] | 3,550 [3,015–3,615] | 118 [99.7–124] | 146 (500) | incremental 500 | 30.29× | 1.03× |

#### Edits per scenario

Every scenario has the declared 30 edits.

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- conn / components / delete: B/C = 0.95× (500 pairs)
- sssp / hub / delete: B/C = 0.99× (500 pairs)
- sssp / components / delete: B/C = 0.99× (500 pairs)
- conn / ring / delete: B/C = 0.99× (500 pairs)
- sssp / grid / global: B/C = 1.00× (500 pairs)
- sssp / chain / delete: B/C = 1.00× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 2,165 | 3.34 | 0.00 | 2,797 | 0.51 | 28.7 | 1,172 |
| conn | delete | B | 0.44 | 85.2 | 3.41 | 4,580 | 26.5 | 1,593 | 63.0 |
| conn | delete | C | 0.46 | 82.9 | 3.33 | 4,501 | 25.3 | 1,587 | 60.3 |
| conn | insert | A | 2,161 | 10.5 | 0.00 | 2,803 | 0.53 | 28.6 | 1,111 |
| conn | insert | B | 0.47 | 83.4 | 3.89 | 4,659 | 26.6 | 1,592 | 56.9 |
| conn | insert | C | 0.32 | 86.9 | 3.17 | 8.60 | 16.1 | 1,569 | 30.3 |
| sssp | decrease | A | 1,047 | 1.43 | 0.00 | 8,629 | 0.57 | 31.9 | 1,065 |
| sssp | decrease | B | 0.64 | 86.9 | 4.59 | 18,706 | 31.7 | 160 | 110 |
| sssp | decrease | C | 0.43 | 80.5 | 3.50 | 42.0 | 9.55 | 11.3 | 38.2 |
| sssp | delete | A | 1,058 | 1.27 | 0.00 | 8,584 | 0.57 | 31.4 | 1,062 |
| sssp | delete | B | 0.65 | 91.0 | 4.70 | 18,868 | 32.4 | 155 | 121 |
| sssp | delete | C | 0.67 | 92.7 | 4.34 | 18,739 | 30.3 | 164 | 113 |
| sssp | global | A | 1,056 | 3.65 | 0.00 | 9,234 | 0.58 | 162 | 1,094 |
| sssp | global | B | 0.62 | 89.5 | 4.92 | 19,003 | 31.2 | 711 | 125 |
| sssp | global | C | 0.65 | 90.0 | 4.86 | 12,266 | 27.8 | 640 | 98.9 |
| sssp | local | A | 999 | 2.77 | 0.00 | 8,582 | 0.56 | 32.5 | 959 |
| sssp | local | B | 0.63 | 84.8 | 4.44 | 18,697 | 31.1 | 162 | 97.6 |
| sssp | local | C | 0.44 | 81.6 | 3.52 | 59.3 | 10.9 | 17.2 | 41.6 |
| sssp | mixed | A | 1,091 | 3.17 | 0.00 | 8,640 | 0.57 | 31.7 | 1,139 |
| sssp | mixed | B | 0.66 | 91.7 | 6.71 | 18,933 | 33.3 | 154 | 123 |
| sssp | mixed | C | 0.59 | 87.9 | 6.09 | 15,419 | 19.6 | 137 | 69.2 |
| sssp | nonimproving | A | 959 | 3.95 | 0.00 | 8,564 | 0.57 | 30.0 | 858 |
| sssp | nonimproving | B | 0.62 | 87.5 | 4.96 | 18,525 | 31.0 | 136 | 86.1 |
| sssp | nonimproving | C | 0.47 | 99.6 | 4.43 | 11.6 | 16.4 | 0.46 | 38.1 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 6,577.3 [6,339.9–6,684.6] | 11,629.2 [11,125.7–11,842.8] | 4,429.2 [4,081.1–4,487.0] | 1.49× | 2.63× | 90.4 | 3,734.6 | 25 scenarios |
| sssp | grid | 600 | 4,624.6 [4,535.7–4,661.6] | 9,707.0 [8,577.6–9,858.0] | 4,287.0 [4,087.3–4,349.2] | 1.08× | 2.26× | 79.4 | 689.7 | 116 scenarios |
| sssp | components | 600 | 1,392.7 [1,359.8–1,402.2] | 783.1 [760.0–816.8] | 365.1 [341.4–380.8] | 3.81× | 2.15× | 78.5 | 1,842.0 | 43 scenarios |
| sssp | hub | 600 | 5,810.5 [5,674.5–5,856.5] | 10,418.6 [9,172.7–10,775.1] | 2,988.1 [2,665.2–3,157.5] | 1.94× | 3.49× | 97.5 | 4,872.2 | 21 scenarios |
| sssp | chain | 600 | 7,299.1 [7,187.1–7,388.3] | 7,875.7 [7,831.7–7,907.5] | 4,631.0 [4,585.7–4,681.8] | 1.58× | 1.70× | 72.7 | 4,567.9 | 16 scenarios |
| conn | ring | 200 | 1,328.2 [1,057.5–1,399.7] | 1,403.5 [1,147.9–1,459.6] | 914.2 [790.1–963.1] | 1.45× | 1.54× | 71.9 | 2,436.4 | 30 scenarios |
| conn | grid | 200 | 1,018.7 [923.9–1,033.9] | 1,199.6 [1,083.7–1,213.0] | 749.4 [708.5–780.0] | 1.36× | 1.60× | 62.4 | 1,677.9 | 38 scenarios |
| conn | components | 200 | 1,494.7 [1,200.9–1,631.9] | 1,416.4 [1,207.0–1,444.3] | 916.9 [840.4–1,004.2] | 1.63× | 1.54× | 68.9 | 3,238.7 | 22 scenarios |
| conn | hub | 200 | 1,710.7 [1,497.1–1,811.7] | 1,606.0 [1,424.1–1,687.5] | 1,004.7 [896.3–1,068.5] | 1.70× | 1.60× | 74.8 | 3,896.0 | 20 scenarios |
| conn | chain | 200 | 963.6 [875.6–989.7] | 1,035.6 [964.4–1,048.3] | 687.0 [664.4–696.5] | 1.40× | 1.51× | 61.2 | 1,676.7 | 37 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| conn | chain | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | chain | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | components | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | components | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | grid | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | grid | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | hub | B | 30 | 99.0% / 99.0% | 99.9% / 99.9% | n/a |
| conn | hub | C | 30 | 99.0% / 99.0% | 99.9% / 99.9% | n/a |
| conn | ring | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | ring | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| sssp | chain | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | chain | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.5% / 0.0% |
| sssp | components | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | components | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 68.8% / 0.0% |
| sssp | grid | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | grid | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 96.4% / 0.0% |
| sssp | hub | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | hub | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 98.6% / 0.0% |
| sssp | ring | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | ring | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 96.2% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 6,095 | 10,357 | 7.6 MiB | 48.4 MiB | 725.4 MiB | 6.1 MiB (100) | 928 B |
| sssp | ring | B | 85,765 | 18,880 | 15.2 MiB | 96.8 MiB | 142.3 MiB | 857.8 KiB (100) | 928 B |
| sssp | ring | C | 86,517 | 20,045 | 15.2 MiB | 96.7 MiB | 135.6 MiB | 274.2 KiB (100) | 928 B |
| sssp | grid | A | 6,034 | 7,183 | 7.5 MiB | 46.5 MiB | 726.6 MiB | 6.1 MiB (100) | 928 B |
| sssp | grid | B | 79,120 | 15,319 | 15.2 MiB | 96.6 MiB | 144.0 MiB | 856.6 KiB (100) | 928 B |
| sssp | grid | C | 78,295 | 15,383 | 15.2 MiB | 96.7 MiB | 142.2 MiB | 303.3 KiB (100) | 928 B |
| sssp | components | A | 5,907 | 995 | 7.6 MiB | 43.2 MiB | 723.1 MiB | 6.1 MiB (100) | 928 B |
| sssp | components | B | 87,382 | 1,913 | 14.5 MiB | 96.0 MiB | 96.1 MiB | 120.0 KiB (100) | 928 B |
| sssp | components | C | 83,806 | 1,731 | 14.5 MiB | 96.1 MiB | 96.1 MiB | 64.0 KiB (100) | 928 B |
| sssp | hub | A | 5,450 | 8,478 | 7.6 MiB | 45.9 MiB | 731.7 MiB | 6.1 MiB (100) | 928 B |
| sssp | hub | B | 90,745 | 16,634 | 15.2 MiB | 96.6 MiB | 139.5 MiB | 866.4 KiB (100) | 928 B |
| sssp | hub | C | 91,844 | 18,983 | 15.2 MiB | 96.7 MiB | 138.1 MiB | 242.4 KiB (100) | 928 B |
| sssp | chain | A | 6,165 | 10,045 | 7.6 MiB | 49.2 MiB | 728.9 MiB | 6.1 MiB (100) | 928 B |
| sssp | chain | B | 77,442 | 12,842 | 15.2 MiB | 96.7 MiB | 143.9 MiB | 851.8 KiB (100) | 928 B |
| sssp | chain | C | 76,092 | 12,819 | 15.2 MiB | 96.7 MiB | 144.4 MiB | 710.6 KiB (100) | 928 B |
| conn | ring | A | 15,592 | 4,072 | 13.7 MiB | 63.3 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | ring | B | 85,639 | 6,536 | 13.9 MiB | 107.1 MiB | 107.1 MiB | 471.9 KiB (100) | 928 B |
| conn | ring | C | 85,513 | 6,157 | 13.9 MiB | 107.1 MiB | 107.2 MiB | 257.3 KiB (100) | 928 B |
| conn | grid | A | 13,800 | 2,963 | 13.6 MiB | 63.1 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | grid | B | 74,884 | 4,070 | 13.9 MiB | 107.0 MiB | 107.0 MiB | 471.5 KiB (100) | 928 B |
| conn | grid | C | 74,851 | 4,258 | 13.9 MiB | 106.9 MiB | 107.1 MiB | 256.8 KiB (100) | 928 B |
| conn | components | A | 15,724 | 3,523 | 13.8 MiB | 64.1 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | components | B | 84,139 | 5,956 | 13.9 MiB | 106.5 MiB | 106.5 MiB | 472.0 KiB (100) | 928 B |
| conn | components | C | 82,361 | 5,362 | 13.9 MiB | 106.5 MiB | 106.5 MiB | 260.5 KiB (100) | 928 B |
| conn | hub | A | 16,499 | 3,410 | 13.7 MiB | 63.4 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | hub | B | 93,081 | 8,472 | 14.0 MiB | 107.0 MiB | 107.2 MiB | 474.4 KiB (100) | 928 B |
| conn | hub | C | 87,259 | 7,128 | 14.0 MiB | 107.1 MiB | 107.1 MiB | 259.7 KiB (100) | 928 B |
| conn | chain | A | 13,616 | 2,867 | 13.7 MiB | 63.2 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | chain | B | 72,730 | 2,784 | 13.9 MiB | 107.2 MiB | 107.1 MiB | 469.2 KiB (100) | 928 B |
| conn | chain | C | 75,140 | 2,779 | 13.9 MiB | 107.1 MiB | 107.0 MiB | 254.5 KiB (100) | 928 B |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

Retained bytes per sibling are what dropping only the retained siblings frees while the harness's per-scenario records stay allocated; bytes left after drop exclude those records (measured as the size of a copy).

<!-- BENCH standard-0.5:END -->

<!-- BENCH smoke-0.5:START -->
### Run `smoke-bench-20261231T045634Z` — profile `smoke`, method C policy `conservative`

- Platform: Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, AMD EPYC 9V74 80-Core Processor, 4 logical CPUs; toolchain: default host toolchain from rust-toolchain.toml; generator `gen-v2/splitmix64`, seed 20261220; release profile: codegen-units=4, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Logical edges of the generated graphs (requested 5,000): shortest paths (directed): ring 5,000, grid 5,000, components 5,000, hub 5,000, chain 5,000; connectivity (undirected): ring 5,000, grid 5,000, components 5,000, hub 5,000, chain 5,000.
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: every vertex of every scenario (unreachable included) compared with an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: ru_maxrss from wait4() of the child (macOS bytes, Linux KiB*1024).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries; materialize = the list of vertices whose distance or canonical component label changed against the base version, with both values; the same list for every method, compared with the oracle outside timed blocks.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 250/250 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 18.18 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 16.27 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 2.62 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 9.12 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 35.59 over 50 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 16.1 KiB vs A 109.5 KiB (85.3% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 6.4 KiB vs A 109.5 KiB (94.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 12.9 KiB vs A 109.5 KiB (88.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 9.0 KiB vs A 110.4 KiB (91.8% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 12.8 KiB vs A 109.5 KiB (88.4% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.450% / 3.600% | 114 [114–115] | 139 [137–140] | 7.31 [7.05–7.70] | 12.2 (50) | incremental 50 | 18.58× | 0.83× |
| ring | delete | 0.600% / 2.900% | 115 [114–116] | 139 [138–142] | 142 [142–143] | 157 (50) | rebuild 50 | 0.98× | 0.82× |
| ring | global | 94.500% / 95.800% | 118 [118–118] | 144 [143–146] | 130 [127–131] | 147 (50) | incremental 50 | 1.13× | 0.81× |
| ring | local | 0.600% / 0.700% | 116 [114–117] | 140 [136–141] | 7.66 [7.40–8.01] | 17.3 (50) | incremental 50 | 18.18× | 0.83× |
| ring | mixed | 0.300% / 56.400% | 115 [115–117] | 138 [138–141] | 142 [140–143] | 153 (50) | incremental 15, rebuild 35 | 0.98× | 0.84× |
| ring | nonimproving | 0.000% / 0.000% | 117 [116–121] | 143 [142–146] | 6.49 [6.21–6.81] | 40.0 (50) | incremental 50 | 21.99× | 0.82× |
| grid | decrease | 0.550% / 29.300% | 93.9 [92.1–95.2] | 119 [118–121] | 6.80 [6.71–6.99] | 54.2 (50) | incremental 50 | 17.18× | 0.78× |
| grid | delete | 0.650% / 27.300% | 93.8 [91.9–95.2] | 120 [119–122] | 122 [122–123] | 136 (50) | rebuild 50 | 0.98× | 0.77× |
| grid | global | 96.950% / 99.200% | 98.1 [97.6–98.4] | 126 [126–127] | 142 [141–143] | 158 (50) | incremental 50 | 0.89× | 0.78× |
| grid | local | 0.600% / 0.800% | 94.7 [93.5–96.4] | 122 [120–123] | 7.41 [7.27–7.96] | 14.9 (50) | incremental 50 | 16.27× | 0.78× |
| grid | mixed | 0.200% / 0.900% | 94.6 [91.6–95.8] | 120 [120–122] | 124 [122–126] | 129 (50) | incremental 15, rebuild 35 | 0.98× | 0.78× |
| grid | nonimproving | 0.000% / 0.000% | 93.6 [93.0–95.0] | 122 [122–124] | 6.54 [6.35–6.72] | 35.6 (50) | incremental 50 | 18.84× | 0.77× |
| components | decrease | 0.000% / 0.000% | 25.0 [24.5–26.7] | 12.8 [12.5–13.5] | 5.83 [5.74–6.00] | 6.81 (50) | incremental 50 | 2.24× | 1.95× |
| components | delete | 0.300% / 1.300% | 27.5 [27.0–28.0] | 15.9 [15.8–16.4] | 18.0 [17.7–18.4] | 23.3 (50) | rebuild 50 | 0.90× | 1.78× |
| components | global | 4.700% / 5.100% | 27.0 [26.2–29.2] | 12.7 [12.4–13.5] | 11.6 [11.0–12.1] | 14.4 (50) | incremental 50 | 1.17× | 2.05× |
| components | local | 0.700% / 0.800% | 28.8 [28.1–29.1] | 17.2 [17.1–18.1] | 6.72 [6.60–6.75] | 12.5 (50) | incremental 50 | 2.62× | 1.66× |
| components | mixed | 0.200% / 0.400% | 27.0 [26.2–29.4] | 15.9 [15.5–16.5] | 8.70 [8.30–8.74] | 21.0 (50) | incremental 30, rebuild 20 | 2.00× | 1.76× |
| components | nonimproving | 0.000% / 0.000% | 26.1 [25.1–27.0] | 13.1 [12.8–13.8] | 5.96 [5.88–6.39] | 32.0 (50) | incremental 50 | 2.20× | 1.94× |
| hub | decrease | 0.050% / 0.300% | 75.3 [72.2–79.6] | 84.0 [83.5–84.8] | 7.63 [7.29–8.04] | 10.2 (50) | incremental 50 | 10.51× | 0.92× |
| hub | delete | 0.200% / 0.300% | 77.6 [76.3–81.1] | 94.1 [93.5–95.2] | 97.7 [96.1–98.6] | 108 (50) | rebuild 50 | 0.97× | 0.82× |
| hub | global | 0.150% / 0.200% | 79.2 [78.6–80.0] | 94.1 [93.4–94.6] | 7.47 [7.27–7.67] | 8.76 (50) | incremental 50 | 12.53× | 0.84× |
| hub | local | 0.500% / 0.500% | 77.6 [75.7–79.7] | 96.3 [95.8–96.9] | 10.5 [10.2–10.6] | 17.1 (50) | incremental 50 | 9.12× | 0.81× |
| hub | mixed | 0.200% / 0.300% | 75.3 [73.1–77.6] | 91.4 [90.5–93.5] | 94.3 [92.8–97.1] | 110 (50) | incremental 15, rebuild 35 | 0.97× | 0.83× |
| hub | nonimproving | 0.000% / 0.000% | 75.1 [73.7–82.1] | 72.2 [70.3–75.8] | 6.64 [6.43–6.88] | 32.7 (50) | incremental 50 | 10.52× | 1.03× |
| chain | decrease | 69.700% / 97.100% | 185 [184–187] | 208 [207–208] | 99.5 [98.1–101] | 189 (50) | incremental 50 | 2.10× | 0.89× |
| chain | delete | 58.150% / 92.900% | 185 [184–191] | 206 [205–212] | 209 [208–210] | 228 (50) | rebuild 50 | 0.99× | 0.89× |
| chain | global | 99.650% / 99.800% | 188 [185–192] | 208 [208–209] | 69.9 [69.8–70.3] | 173 (50) | incremental 50 | 3.00× | 0.90× |
| chain | local | 0.200% / 0.200% | 182 [177–184] | 195 [192–198] | 5.55 [5.27–6.28] | 13.2 (50) | incremental 50 | 35.59× | 0.94× |
| chain | mixed | 0.200% / 98.000% | 185 [184–187] | 208 [206–208] | 53.5 [52.7–53.7] | 219 (50) | incremental 35, rebuild 15 | 3.98× | 0.89× |
| chain | nonimproving | 0.000% / 0.000% | 187 [186–191] | 208 [207–209] | 6.77 [6.50–7.25] | 40.0 (50) | incremental 50 | 30.42× | 0.90× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 35.8 [34.4–36.2] | 32.1 [31.9–35.3] | 34.1 [32.6–38.3] | 56.6 (50) | rebuild 50 | 0.96× | 1.12× |
| ring | insert | n/a | 44.0 [43.3–45.9] | 42.8 [41.8–44.8] | 8.34 [7.81–8.59] | 38.3 (50) | incremental 50 | 5.20× | 1.04× |
| grid | delete | n/a | 36.1 [34.6–36.6] | 30.3 [30.1–30.6] | 31.9 [31.7–39.5] | 52.4 (50) | rebuild 50 | 0.94× | 1.16× |
| grid | insert | n/a | 45.1 [44.7–45.3] | 42.0 [41.1–44.6] | 8.01 [7.66–8.20] | 38.3 (50) | incremental 50 | 5.15× | 1.09× |
| components | delete | n/a | 35.4 [34.8–36.9] | 31.8 [31.2–31.9] | 33.3 [33.2–34.2] | 50.3 (50) | rebuild 50 | 0.95× | 1.12× |
| components | insert | n/a | 43.0 [42.7–44.3] | 39.0 [39.0–39.4] | 9.27 [9.18–9.46] | 39.8 (50) | incremental 50 | 4.19× | 1.11× |
| hub | delete | n/a | 36.2 [31.7–36.4] | 30.9 [30.3–31.7] | 32.8 [32.0–34.2] | 44.0 (50) | rebuild 50 | 0.91× | 1.13× |
| hub | insert | n/a | 34.8 [34.6–38.0] | 31.2 [30.4–33.1] | 8.40 [8.15–8.46] | 28.8 (50) | incremental 50 | 3.75× | 1.13× |
| chain | delete | n/a | 37.0 [35.3–37.8] | 30.7 [30.1–31.4] | 31.9 [31.1–37.5] | 48.5 (50) | rebuild 50 | 0.94× | 1.19× |
| chain | insert | n/a | 45.3 [43.6–46.2] | 42.7 [42.0–43.0] | 7.92 [7.65–8.24] | 34.2 (50) | incremental 50 | 5.25× | 1.06× |

#### Edits per scenario

Every scenario has the declared 5 edits.

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / grid / global: B/C = 0.89× (50 pairs)
- sssp / components / delete: B/C = 0.90× (50 pairs)
- conn / hub / delete: B/C = 0.91× (50 pairs)
- conn / grid / delete: B/C = 0.94× (50 pairs)
- conn / chain / delete: B/C = 0.94× (50 pairs)
- conn / components / delete: B/C = 0.95× (50 pairs)
- conn / ring / delete: B/C = 0.96× (50 pairs)
- sssp / hub / delete: B/C = 0.97× (50 pairs)
- sssp / hub / mixed: B/C = 0.97× (50 pairs)
- sssp / ring / mixed: B/C = 0.98× (50 pairs)
- sssp / grid / delete: B/C = 0.98× (50 pairs)
- sssp / ring / delete: B/C = 0.98× (50 pairs)
- sssp / grid / mixed: B/C = 0.98× (50 pairs)
- sssp / chain / delete: B/C = 0.99× (50 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 20.6 | 0.23 | 0.00 | 14.9 | 0.09 | 0.58 | 12.1 |
| conn | delete | B | 0.07 | 3.47 | 0.42 | 25.3 | 3.58 | 28.9 | 1.63 |
| conn | delete | C | 0.07 | 3.39 | 0.44 | 26.0 | 3.57 | 28.8 | 1.64 |
| conn | insert | A | 21.0 | 0.71 | 0.00 | 22.4 | 0.09 | 0.59 | 12.6 |
| conn | insert | B | 0.07 | 3.49 | 0.44 | 35.9 | 3.58 | 29.1 | 1.86 |
| conn | insert | C | 0.07 | 3.60 | 0.42 | 0.66 | 3.46 | 28.8 | 1.21 |
| sssp | decrease | A | 21.1 | 0.14 | 0.00 | 93.2 | 0.07 | 0.80 | 12.1 |
| sssp | decrease | B | 0.07 | 3.29 | 0.41 | 133 | 1.91 | 3.04 | 1.61 |
| sssp | decrease | C | 0.07 | 3.42 | 0.38 | 1.55 | 1.80 | 0.56 | 1.21 |
| sssp | delete | A | 20.8 | 0.13 | 0.00 | 93.8 | 0.07 | 0.79 | 11.9 |
| sssp | delete | B | 0.07 | 3.35 | 0.40 | 134 | 1.92 | 3.05 | 1.62 |
| sssp | delete | C | 0.07 | 3.38 | 0.41 | 136 | 1.98 | 3.14 | 1.69 |
| sssp | global | A | 21.2 | 0.39 | 0.00 | 96.0 | 0.07 | 3.11 | 12.2 |
| sssp | global | B | 0.07 | 3.40 | 0.44 | 138 | 2.00 | 15.3 | 1.86 |
| sssp | global | C | 0.07 | 3.30 | 0.46 | 124 | 2.09 | 15.4 | 1.85 |
| sssp | local | A | 20.7 | 0.28 | 0.00 | 94.0 | 0.07 | 0.81 | 12.0 |
| sssp | local | B | 0.07 | 3.42 | 0.43 | 134 | 1.92 | 3.10 | 1.58 |
| sssp | local | C | 0.07 | 3.54 | 0.38 | 1.84 | 1.79 | 0.89 | 1.21 |
| sssp | mixed | A | 21.1 | 0.33 | 0.00 | 93.9 | 0.07 | 0.71 | 12.2 |
| sssp | mixed | B | 0.07 | 3.79 | 0.99 | 132 | 1.91 | 2.92 | 1.82 |
| sssp | mixed | C | 0.07 | 3.84 | 1.03 | 135 | 1.92 | 2.85 | 1.82 |
| sssp | nonimproving | A | 21.1 | 0.45 | 0.00 | 95.3 | 0.08 | 0.59 | 11.9 |
| sssp | nonimproving | B | 0.07 | 3.65 | 0.45 | 137 | 1.90 | 2.67 | 1.78 |
| sssp | nonimproving | C | 0.07 | 3.42 | 0.37 | 0.84 | 1.78 | 0.06 | 1.22 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 60 | 8.1 [8.0–8.1] | 10.7 [10.6–10.9] | 6.1 [6.1–6.2] | 1.32× | 1.74× | 1.6 | 58.8 | 27 scenarios |
| sssp | grid | 60 | 6.8 [6.7–6.9] | 9.6 [9.5–9.6] | 6.0 [5.9–6.7] | 1.13× | 1.60× | 1.6 | 39.6 | 40 scenarios |
| sssp | components | 60 | 2.6 [2.6–2.6] | 2.7 [2.6–2.8] | 2.3 [2.3–2.4] | 1.10× | 1.14× | 1.5 | 28.3 | 52 scenarios |
| sssp | hub | 60 | 5.7 [5.7–5.8] | 7.4 [7.3–7.4] | 4.0 [3.8–4.0] | 1.44× | 1.86× | 1.6 | 54.9 | 29 scenarios |
| sssp | chain | 60 | 12.4 [12.3–12.5] | 14.9 [14.8–15.0] | 7.5 [7.4–7.6] | 1.65× | 1.98× | 1.6 | 108.8 | 15 scenarios |
| conn | ring | 20 | 1.4 [1.4–1.4] | 3.1 [2.9–3.2] | 2.8 [2.6–2.8] | 0.52× | 1.12× | 1.4 | 3.4 | 409 scenarios |
| conn | grid | 20 | 1.4 [1.4–1.5] | 3.1 [3.0–3.1] | 2.7 [2.6–2.7] | 0.53× | 1.14× | 1.3 | 2.7 | 496 scenarios |
| conn | components | 20 | 1.4 [1.4–1.4] | 3.0 [3.0–3.1] | 2.8 [2.7–2.8] | 0.51× | 1.09× | 1.3 | -3.4 | never (C slower per scenario) |
| conn | hub | 20 | 1.3 [1.3–1.3] | 2.9 [2.8–2.9] | 2.7 [2.6–2.7] | 0.49× | 1.07× | 1.3 | -1.0 | never (C slower per scenario) |
| conn | chain | 20 | 1.4 [1.4–1.4] | 3.1 [2.9–3.3] | 2.6 [2.6–2.8] | 0.55× | 1.18× | 1.3 | 4.3 | 294 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| conn | chain | B | 30 | 93.2% / 92.0% | 99.0% / 99.0% | n/a |
| conn | chain | C | 30 | 93.2% / 92.0% | 99.0% / 99.0% | n/a |
| conn | components | B | 30 | 92.4% / 92.0% | 99.0% / 99.0% | n/a |
| conn | components | C | 30 | 92.4% / 92.0% | 99.0% / 99.0% | n/a |
| conn | grid | B | 30 | 92.0% / 92.0% | 99.0% / 99.0% | n/a |
| conn | grid | C | 30 | 92.0% / 92.0% | 99.0% / 99.0% | n/a |
| conn | hub | B | 30 | 92.0% / 92.0% | 99.0% / 99.0% | n/a |
| conn | hub | C | 30 | 92.0% / 92.0% | 99.0% / 99.0% | n/a |
| conn | ring | B | 30 | 92.4% / 92.0% | 99.0% / 99.0% | n/a |
| conn | ring | C | 30 | 92.4% / 92.0% | 99.0% / 99.0% | n/a |
| sssp | chain | B | 90 | 93.2% / 92.0% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | chain | C | 90 | 93.2% / 92.0% | 99.5% / 99.5% | 1.6% / 0.0% |
| sssp | components | B | 90 | 93.2% / 92.0% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | components | C | 90 | 93.2% / 92.0% | 99.5% / 99.5% | 25.0% / 0.0% |
| sssp | grid | B | 90 | 93.2% / 92.0% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | grid | C | 90 | 93.2% / 92.0% | 99.5% / 99.5% | 60.9% / 0.0% |
| sssp | hub | B | 90 | 92.8% / 92.0% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | hub | C | 90 | 92.8% / 92.0% | 99.5% / 99.5% | 92.2% / 0.0% |
| sssp | ring | B | 90 | 92.8% / 92.0% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | ring | C | 90 | 92.8% / 92.0% | 99.5% / 99.5% | 85.9% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 98.0 | 102 | 135.2 KiB | 30.0 MiB | 30.0 MiB | 109.5 KiB (10) | 224 B |
| sssp | ring | B | 1,576 | 154 | 379.4 KiB | 30.0 MiB | 30.0 MiB | 22.2 KiB (10) | 224 B |
| sssp | ring | C | 1,608 | 153 | 379.4 KiB | 30.0 MiB | 30.0 MiB | 12.8 KiB (10) | 224 B |
| sssp | grid | A | 95.7 | 82.1 | 134.5 KiB | 30.0 MiB | 30.0 MiB | 109.5 KiB (10) | 224 B |
| sssp | grid | B | 1,606 | 136 | 379.3 KiB | 30.0 MiB | 30.0 MiB | 22.0 KiB (10) | 224 B |
| sssp | grid | C | 1,617 | 133 | 379.3 KiB | 30.0 MiB | 30.0 MiB | 12.9 KiB (10) | 224 B |
| sssp | components | A | 94.1 | 13.6 | 135.0 KiB | 30.0 MiB | 30.0 MiB | 109.5 KiB (10) | 224 B |
| sssp | components | B | 1,569 | 25.7 | 364.9 KiB | 30.0 MiB | 30.0 MiB | 7.6 KiB (10) | 224 B |
| sssp | components | C | 1,542 | 24.9 | 364.9 KiB | 30.0 MiB | 30.0 MiB | 6.4 KiB (10) | 224 B |
| sssp | hub | A | 93.8 | 63.8 | 142.3 KiB | 30.0 MiB | 30.0 MiB | 110.4 KiB (10) | 224 B |
| sssp | hub | B | 1,586 | 104 | 381.0 KiB | 30.0 MiB | 30.0 MiB | 23.3 KiB (10) | 224 B |
| sssp | hub | C | 1,616 | 104 | 381.0 KiB | 30.0 MiB | 30.0 MiB | 9.0 KiB (10) | 224 B |
| sssp | chain | A | 98.6 | 169 | 136.5 KiB | 30.0 MiB | 30.0 MiB | 109.5 KiB (10) | 224 B |
| sssp | chain | B | 1,604 | 233 | 379.6 KiB | 30.0 MiB | 30.0 MiB | 22.0 KiB (10) | 224 B |
| sssp | chain | C | 1,666 | 219 | 379.6 KiB | 30.0 MiB | 30.0 MiB | 16.1 KiB (10) | 224 B |
| conn | ring | A | 229 | 30.8 | 241.5 KiB | 30.0 MiB | 30.0 MiB | 184.4 KiB (10) | 224 B |
| conn | ring | B | 1,598 | 52.9 | 353.9 KiB | 30.0 MiB | 30.0 MiB | 14.5 KiB (10) | 224 B |
| conn | ring | C | 1,581 | 51.2 | 353.9 KiB | 30.0 MiB | 30.0 MiB | 10.2 KiB (10) | 224 B |
| conn | grid | A | 230 | 31.1 | 242.9 KiB | 30.0 MiB | 30.0 MiB | 184.3 KiB (10) | 224 B |
| conn | grid | B | 1,597 | 50.7 | 354.0 KiB | 30.0 MiB | 30.0 MiB | 14.5 KiB (10) | 224 B |
| conn | grid | C | 1,552 | 49.7 | 354.0 KiB | 30.0 MiB | 30.0 MiB | 10.2 KiB (10) | 224 B |
| conn | components | A | 225 | 27.5 | 241.9 KiB | 30.0 MiB | 30.0 MiB | 184.4 KiB (10) | 224 B |
| conn | components | B | 1,490 | 47.7 | 353.9 KiB | 30.0 MiB | 30.0 MiB | 14.6 KiB (10) | 224 B |
| conn | components | C | 1,486 | 45.9 | 353.9 KiB | 30.0 MiB | 30.0 MiB | 11.2 KiB (10) | 224 B |
| conn | hub | A | 219 | 22.0 | 245.1 KiB | 30.0 MiB | 30.0 MiB | 184.3 KiB (10) | 224 B |
| conn | hub | B | 1,540 | 39.9 | 354.6 KiB | 30.0 MiB | 30.0 MiB | 15.1 KiB (10) | 224 B |
| conn | hub | C | 1,550 | 38.9 | 354.6 KiB | 30.0 MiB | 30.0 MiB | 10.7 KiB (10) | 224 B |
| conn | chain | A | 228 | 29.2 | 242.6 KiB | 30.0 MiB | 30.0 MiB | 184.4 KiB (10) | 224 B |
| conn | chain | B | 1,550 | 47.1 | 354.0 KiB | 30.0 MiB | 30.0 MiB | 14.4 KiB (10) | 224 B |
| conn | chain | C | 1,487 | 49.4 | 354.0 KiB | 30.0 MiB | 30.0 MiB | 10.1 KiB (10) | 224 B |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

Retained bytes per sibling are what dropping only the retained siblings frees while the harness's per-scenario records stay allocated; bytes left after drop exclude those records (measured as the size of a copy).

<!-- BENCH smoke-0.5:END -->

### 0.4.0 runs after issues 5, 8 and 11

Runs `standard-20261222` and `standard-20261222-dynamic` measured the merged 0.4.0 code (commit
`58a0011`: [decision 59](decisions.md) for near-global shortest-path updates and
[decision 63](decisions.md) for the storage layout; the index changes of decisions 60–62 do not
touch these indexes). Runs `standard-20261222-base` and `standard-20261222-base-dynamic` measured
the code before that work (commit `ec08577`) with the same generator (`--generator gen-v1`, the
plans of the 0.2 runs below), seeds, profile and harness flags, on the same machine and the same
day, back to back in the order base, 0.4.0, 0.4.0 dynamic, base dynamic; every scenario was
compared on all vertices with the independent oracle (0 mismatches) and no process failed. Method
A does not use the library: its geometric means of 1.00–1.01× bound the drift between the runs. An
unrelated Node.js test process of another project kept one of the 20 hardware threads busy during
all four runs (and since 2026-12-20, so also during the 0.2 and 0.3 runs; see the run hygiene note
under [Findings](#findings)).

<!-- BENCH compare-0.4:START -->
### 0.4.0 before/after, default policy: `standard-20261222-base` → `standard-20261222` (profile `standard`)

Same generator (gen-v1), seeds, profile, harness flags and machine, run back to back on the same day; only the library changed: commit ec08577 before the work on issues 5, 8, 9, 10 and 11, commit 58a0011 after it (decisions 59-63). Method A does not use the library, so its ratio measures run-to-run drift. Ratios are after/before of the median branch→probe time (lower is faster); geometric mean and range over all workload × cohort cells of the stream family.

| Kind | Method | cells | geometric mean after/before | min | max |
|---|---|---|---|---|---|
| conn | A | 10 | 1.01× | 0.99× | 1.06× |
| conn | B | 10 | 1.04× | 1.00× | 1.08× |
| conn | C | 10 | 0.97× | 0.87× | 1.05× |
| sssp | A | 30 | 1.00× | 0.98× | 1.04× |
| sssp | B | 30 | 1.02× | 0.97× | 1.05× |
| sssp | C | 30 | 0.92× | 0.74× | 1.09× |

Shortest paths, median branch→probe µs before → after (stream family):

| Workload | Cohort | A | B | C | B/C paired before → after | A/B paired before → after |
|---|---|---|---|---|---|---|
| chain | decrease | 10,063 → 10,114 | 9,861 → 9,949 | 10,901 → 9,338 | 0.91× → 1.08× | 1.02× → 1.01× |
| chain | delete | 10,088 → 10,059 | 9,829 → 10,020 | 9,907 → 10,077 | 0.99× → 1.00× | 1.02× → 1.00× |
| chain | global | 10,535 → 10,481 | 9,992 → 10,189 | 12,567 → 10,178 | 0.80× → 1.01× | 1.05× → 1.02× |
| chain | local | 10,860 → 10,855 | 9,775 → 10,012 | 46.9 → 51.1 | 209.84× → 195.67× | 1.11× → 1.09× |
| chain | mixed | 10,138 → 10,095 | 9,905 → 9,980 | 3,250 → 2,799 | 3.08× → 3.58× | 1.03× → 1.01× |
| chain | nonimproving | 11,188 → 11,266 | 9,939 → 10,327 | 135 → 109 | 74.13× → 95.04× | 1.12× → 1.09× |
| components | decrease | 2,995 → 2,942 | 941 → 945 | 98.9 → 82.3 | 9.57× → 11.51× | 3.15× → 3.12× |
| components | delete | 2,942 → 3,000 | 968 → 937 | 952 → 928 | 0.99× → 1.00× | 3.10× → 3.14× |
| components | global | 3,091 → 3,225 | 961 → 970 | 488 → 466 | 2.03× → 2.13× | 3.23× → 3.40× |
| components | local | 3,862 → 3,931 | 869 → 886 | 78.0 → 81.8 | 11.28× → 11.22× | 4.41× → 4.29× |
| components | mixed | 3,068 → 3,046 | 924 → 973 | 158 → 145 | 5.78× → 6.31× | 3.21× → 3.13× |
| components | nonimproving | 3,945 → 3,942 | 935 → 965 | 103 → 76.0 | 9.00× → 12.44× | 4.10× → 4.03× |
| grid | decrease | 7,539 → 7,619 | 8,193 → 8,513 | 152 → 136 | 54.84× → 63.92× | 0.91× → 0.89× |
| grid | delete | 7,495 → 7,403 | 8,263 → 8,472 | 8,163 → 8,470 | 1.02× → 1.01× | 0.90× → 0.87× |
| grid | global | 8,427 → 8,561 | 8,559 → 8,972 | 9,897 → 9,048 | 0.87× → 0.99× | 0.98× → 0.95× |
| grid | local | 8,420 → 8,475 | 8,274 → 8,472 | 155 → 141 | 53.61× → 61.33× | 1.02× → 1.00× |
| grid | mixed | 7,439 → 7,450 | 8,222 → 8,475 | 214 → 185 | 39.29× → 44.64× | 0.90× → 0.87× |
| grid | nonimproving | 8,411 → 8,554 | 8,265 → 8,570 | 130 → 108 | 64.79× → 80.75× | 1.02× → 0.98× |
| hub | decrease | 9,152 → 9,139 | 10,713 → 10,840 | 152 → 147 | 69.49× → 74.75× | 0.87× → 0.85× |
| hub | delete | 9,119 → 9,084 | 10,576 → 10,778 | 10,691 → 10,794 | 0.99× → 1.01× | 0.86× → 0.84× |
| hub | global | 9,190 → 9,298 | 10,785 → 11,051 | 2,096 → 2,114 | 5.01× → 5.44× | 0.86× → 0.84× |
| hub | local | 9,382 → 9,333 | 10,969 → 11,078 | 178 → 186 | 60.63× → 59.40× | 0.86× → 0.86× |
| hub | mixed | 9,102 → 9,088 | 10,564 → 10,694 | 191 → 186 | 52.60× → 56.32× | 0.86× → 0.85× |
| hub | nonimproving | 10,164 → 10,209 | 10,903 → 11,035 | 138 → 115 | 78.66× → 96.32× | 0.93× → 0.93× |
| ring | decrease | 9,558 → 9,582 | 10,609 → 10,652 | 162 → 139 | 65.74× → 77.02× | 0.90× → 0.90× |
| ring | delete | 9,528 → 9,620 | 10,534 → 10,596 | 10,584 → 10,616 | 0.99× → 1.00× | 0.90× → 0.90× |
| ring | global | 10,328 → 10,383 | 11,304 → 11,425 | 8,804 → 7,906 | 1.31× → 1.46× | 0.91× → 0.90× |
| ring | local | 10,335 → 10,389 | 10,612 → 10,702 | 172 → 149 | 62.49× → 71.53× | 0.97× → 0.97× |
| ring | mixed | 9,546 → 9,587 | 10,639 → 10,564 | 10,094 → 10,092 | 1.18× → 1.19× | 0.89× → 0.90× |
| ring | nonimproving | 10,579 → 10,602 | 10,575 → 10,816 | 140 → 113 | 76.12× → 96.04× | 0.98× → 0.98× |

Complete repeated workflow (stream family), median total ms before → after:

| Kind | Workload | A | B | C | A/C before → after |
|---|---|---|---|---|---|
| conn | chain | 1,621 → 1,627 | 874 → 914 | 611 → 623 | 2.65× → 2.61× |
| conn | components | 1,772 → 1,768 | 1,029 → 1,053 | 721 → 729 | 2.46× → 2.43× |
| conn | grid | 1,356 → 1,364 | 891 → 923 | 631 → 639 | 2.15× → 2.13× |
| conn | hub | 1,675 → 1,706 | 1,071 → 1,094 | 739 → 755 | 2.27× → 2.26× |
| conn | ring | 1,744 → 1,758 | 1,027 → 1,051 | 709 → 724 | 2.46× → 2.43× |
| sssp | chain | 7,429 → 7,459 | 6,886 → 7,034 | 4,763 → 4,385 | 1.56× → 1.70× |
| sssp | components | 2,731 → 2,755 | 681 → 678 | 334 → 310 | 8.18× → 8.88× |
| sssp | grid | 5,759 → 5,828 | 5,595 → 5,758 | 2,699 → 2,655 | 2.13× → 2.20× |
| sssp | hub | 6,541 → 6,552 | 6,857 → 7,007 | 2,079 → 2,068 | 3.15× → 3.17× |
| sssp | ring | 6,968 → 7,012 | 6,973 → 6,995 | 2,894 → 2,807 | 2.41× → 2.50× |

One-time costs (stream family), median before → after:

| Kind | Workload | Method | ingest ms | after/before | first index ms | base live bytes |
|---|---|---|---|---|---|---|
| conn | chain | A | 10.5 → 10.6 | 1.01× | 1.6 → 1.6 | 13.3 MiB → 13.3 MiB |
| conn | chain | B | 43.4 → 45.6 | 1.05× | 2.4 → 2.5 | 13.6 MiB → 13.7 MiB |
| conn | chain | C | 42.7 → 44.7 | 1.05× | 2.2 → 2.4 | 13.6 MiB → 13.7 MiB |
| conn | components | A | 11.5 → 11.7 | 1.02× | 2.2 → 2.2 | 13.8 MiB → 13.8 MiB |
| conn | components | B | 48.8 → 48.3 | 0.99× | 3.3 → 3.1 | 13.8 MiB → 13.9 MiB |
| conn | components | C | 48.9 → 50.7 | 1.04× | 3.2 → 3.3 | 13.8 MiB → 13.9 MiB |
| conn | grid | A | 7.7 → 7.7 | 1.00× | 1.8 → 1.8 | 9.2 MiB → 9.2 MiB |
| conn | grid | B | 34.6 → 35.9 | 1.04× | 2.8 → 2.9 | 11.3 MiB → 11.4 MiB |
| conn | grid | C | 34.5 → 35.3 | 1.02× | 2.7 → 3.0 | 11.3 MiB → 11.4 MiB |
| conn | hub | A | 12.2 → 11.7 | 0.96× | 2.2 → 2.5 | 11.9 MiB → 11.9 MiB |
| conn | hub | B | 52.0 → 50.4 | 0.97× | 3.8 → 3.7 | 12.8 MiB → 13.0 MiB |
| conn | hub | C | 48.3 → 52.5 | 1.09× | 3.6 → 3.6 | 12.8 MiB → 13.0 MiB |
| conn | ring | A | 11.7 → 11.5 | 0.98× | 2.3 → 2.3 | 13.8 MiB → 13.8 MiB |
| conn | ring | B | 49.1 → 48.7 | 0.99× | 3.5 → 3.4 | 13.8 MiB → 13.9 MiB |
| conn | ring | C | 48.6 → 48.3 | 0.99× | 3.5 → 3.7 | 13.8 MiB → 13.9 MiB |
| sssp | chain | A | 5.7 → 5.8 | 1.02× | 7.6 → 7.9 | 7.4 MiB → 7.4 MiB |
| sssp | chain | B | 48.3 → 49.3 | 1.02× | 10.3 → 10.8 | 14.8 MiB → 15.0 MiB |
| sssp | chain | C | 49.3 → 51.7 | 1.05× | 10.4 → 10.8 | 14.8 MiB → 15.0 MiB |
| sssp | components | A | 5.9 → 5.7 | 0.97× | 0.7 → 0.7 | 7.6 MiB → 7.6 MiB |
| sssp | components | B | 52.9 → 55.2 | 1.04× | 1.1 → 1.2 | 14.3 MiB → 14.5 MiB |
| sssp | components | C | 53.6 → 56.7 | 1.06× | 1.2 → 1.2 | 14.3 MiB → 14.5 MiB |
| sssp | grid | A | 5.6 → 5.8 | 1.02× | 5.1 → 5.3 | 7.4 MiB → 7.4 MiB |
| sssp | grid | B | 52.5 → 50.6 | 0.96× | 9.8 → 8.6 | 14.9 MiB → 15.0 MiB |
| sssp | grid | C | 48.4 → 51.9 | 1.07× | 8.3 → 9.8 | 14.9 MiB → 15.0 MiB |
| sssp | hub | A | 5.2 → 5.1 | 0.98× | 7.0 → 7.4 | 7.6 MiB → 7.6 MiB |
| sssp | hub | B | 59.7 → 62.8 | 1.05× | 10.6 → 11.9 | 15.1 MiB → 15.2 MiB |
| sssp | hub | C | 59.2 → 61.8 | 1.04× | 10.7 → 12.0 | 15.1 MiB → 15.2 MiB |
| sssp | ring | A | 5.7 → 5.7 | 0.99× | 7.5 → 7.1 | 7.6 MiB → 7.6 MiB |
| sssp | ring | B | 51.2 → 52.7 | 1.03× | 10.7 → 11.0 | 15.1 MiB → 15.2 MiB |
| sssp | ring | C | 52.1 → 53.0 | 1.02× | 11.0 → 11.0 | 15.1 MiB → 15.2 MiB |

<!-- BENCH compare-0.4:END -->

<!-- BENCH compare-0.4-dynamic:START -->
### 0.4.0 before/after, dynamic policy: `standard-20261222-base-dynamic` → `standard-20261222-dynamic` (profile `standard`)

Same generator (gen-v1), seeds, profile, harness flags and machine, run back to back on the same day; only the library changed: commit ec08577 before the work on issues 5, 8, 9, 10 and 11, commit 58a0011 after it (decisions 59-63). Method A does not use the library, so its ratio measures run-to-run drift. Ratios are after/before of the median branch→probe time (lower is faster); geometric mean and range over all workload × cohort cells of the stream family.

| Kind | Method | cells | geometric mean after/before | min | max |
|---|---|---|---|---|---|
| conn | A | 10 | 1.00× | 0.96× | 1.04× |
| conn | B | 10 | 1.05× | 1.03× | 1.06× |
| conn | C | 10 | 0.95× | 0.89× | 1.02× |
| sssp | A | 30 | 1.01× | 0.99× | 1.06× |
| sssp | B | 30 | 1.02× | 1.00× | 1.09× |
| sssp | C | 30 | 0.89× | 0.72× | 1.10× |

Shortest paths, median branch→probe µs before → after (stream family):

| Workload | Cohort | A | B | C | B/C paired before → after | A/B paired before → after |
|---|---|---|---|---|---|---|
| chain | decrease | 10,090 → 10,067 | 9,834 → 9,971 | 10,885 → 9,227 | 0.91× → 1.09× | 1.02× → 1.00× |
| chain | delete | 10,033 → 10,031 | 9,796 → 10,020 | 11,128 → 11,427 | 0.88× → 0.88× | 1.02× → 1.00× |
| chain | global | 10,429 → 10,453 | 10,043 → 10,180 | 12,478 → 10,059 | 0.80× → 1.01× | 1.04× → 1.02× |
| chain | local | 10,816 → 10,790 | 9,677 → 9,875 | 45.6 → 50.0 | 214.65× → 199.60× | 1.11× → 1.08× |
| chain | mixed | 10,128 → 10,137 | 9,899 → 9,972 | 1,781 → 1,452 | 5.50× → 6.89× | 1.03× → 1.01× |
| chain | nonimproving | 11,156 → 11,248 | 9,937 → 10,330 | 134 → 107 | 74.89× → 95.90× | 1.12× → 1.09× |
| components | decrease | 2,967 → 2,949 | 938 → 937 | 97.4 → 83.0 | 9.76× → 11.52× | 3.11× → 3.18× |
| components | delete | 2,965 → 3,005 | 935 → 932 | 100 → 79.5 | 9.30× → 11.54× | 3.15× → 3.24× |
| components | global | 3,073 → 3,264 | 960 → 978 | 489 → 476 | 2.03× → 2.10× | 3.20× → 3.35× |
| components | local | 3,786 → 3,841 | 883 → 892 | 84.0 → 82.2 | 10.82× → 10.86× | 4.19× → 4.29× |
| components | mixed | 2,914 → 2,955 | 919 → 928 | 105 → 89.0 | 8.70× → 10.29× | 3.14× → 3.19× |
| components | nonimproving | 3,881 → 3,970 | 932 → 1,012 | 105 → 76.1 | 8.80× → 12.82× | 4.12× → 3.99× |
| grid | decrease | 7,505 → 7,564 | 8,210 → 8,428 | 148 → 137 | 54.49× → 63.06× | 0.90× → 0.89× |
| grid | delete | 7,453 → 7,409 | 8,204 → 8,459 | 158 → 141 | 52.66× → 60.91× | 0.91× → 0.88× |
| grid | global | 8,462 → 8,426 | 8,500 → 8,937 | 9,851 → 8,917 | 0.85× → 0.99× | 0.97× → 0.95× |
| grid | local | 8,415 → 8,509 | 8,148 → 8,520 | 156 → 139 | 53.31× → 62.37× | 1.03× → 0.99× |
| grid | mixed | 7,400 → 7,442 | 8,224 → 8,435 | 143 → 130 | 57.55× → 66.34× | 0.90× → 0.87× |
| grid | nonimproving | 8,369 → 8,522 | 8,209 → 8,624 | 129 → 108 | 63.20× → 80.81× | 1.03× → 0.99× |
| hub | decrease | 9,130 → 9,075 | 10,673 → 10,921 | 152 → 145 | 70.41× → 75.82× | 0.85× → 0.83× |
| hub | delete | 9,085 → 9,044 | 10,715 → 10,687 | 157 → 148 | 68.21× → 72.71× | 0.85× → 0.85× |
| hub | global | 9,227 → 9,227 | 10,772 → 11,109 | 2,078 → 2,124 | 5.11× → 5.45× | 0.85× → 0.83× |
| hub | local | 9,473 → 9,344 | 10,685 → 11,013 | 180 → 186 | 59.96× → 59.69× | 0.89× → 0.85× |
| hub | mixed | 9,084 → 9,066 | 10,748 → 10,700 | 170 → 164 | 62.86× → 66.10× | 0.85× → 0.85× |
| hub | nonimproving | 10,133 → 10,194 | 10,745 → 10,995 | 138 → 114 | 78.36× → 96.79× | 0.95× → 0.93× |
| ring | decrease | 9,521 → 9,650 | 10,465 → 10,607 | 162 → 139 | 65.40× → 77.31× | 0.90× → 0.90× |
| ring | delete | 9,499 → 9,629 | 10,529 → 10,611 | 160 → 137 | 66.47× → 77.58× | 0.90× → 0.90× |
| ring | global | 10,313 → 10,473 | 11,282 → 11,420 | 8,718 → 8,055 | 1.34× → 1.44× | 0.91× → 0.91× |
| ring | local | 10,323 → 10,511 | 10,561 → 10,645 | 171 → 151 | 62.66× → 71.30× | 0.97× → 0.98× |
| ring | mixed | 9,569 → 9,530 | 10,568 → 10,535 | 164 → 140 | 65.10× → 75.99× | 0.90× → 0.91× |
| ring | nonimproving | 10,514 → 10,654 | 10,586 → 10,731 | 140 → 112 | 75.95× → 96.51× | 0.98× → 0.98× |

Complete repeated workflow (stream family), median total ms before → after:

| Kind | Workload | A | B | C | A/C before → after |
|---|---|---|---|---|---|
| conn | chain | 1,623 → 1,612 | 880 → 904 | 396 → 403 | 4.10× → 4.00× |
| conn | components | 1,804 → 1,737 | 1,008 → 1,055 | 453 → 458 | 3.98× → 3.79× |
| conn | grid | 1,338 → 1,343 | 876 → 918 | 383 → 389 | 3.49× → 3.45× |
| conn | hub | 1,671 → 1,709 | 1,064 → 1,091 | 524 → 541 | 3.19× → 3.16× |
| conn | ring | 1,747 → 1,740 | 1,020 → 1,048 | 429 → 430 | 4.07× → 4.04× |
| sssp | chain | 7,414 → 7,427 | 6,885 → 7,029 | 4,496 → 4,117 | 1.65× → 1.80× |
| sssp | components | 2,694 → 2,760 | 683 → 673 | 199 → 175 | 13.55× → 15.77× |
| sssp | grid | 5,767 → 5,812 | 5,526 → 5,724 | 1,496 → 1,378 | 3.85× → 4.22× |
| sssp | hub | 6,537 → 6,527 | 6,832 → 6,981 | 515 → 489 | 12.70× → 13.34× |
| sssp | ring | 6,968 → 7,067 | 6,962 → 6,993 | 1,242 → 1,145 | 5.61× → 6.17× |

One-time costs (stream family), median before → after:

| Kind | Workload | Method | ingest ms | after/before | first index ms | base live bytes |
|---|---|---|---|---|---|---|
| conn | chain | A | 10.5 → 10.4 | 1.00× | 1.5 → 1.5 | 13.3 MiB → 13.3 MiB |
| conn | chain | B | 43.6 → 43.8 | 1.01× | 2.3 → 2.5 | 13.6 MiB → 13.7 MiB |
| conn | chain | C | 43.1 → 45.6 | 1.06× | 2.3 → 2.5 | 13.6 MiB → 13.7 MiB |
| conn | components | A | 11.6 → 11.5 | 0.99× | 2.2 → 2.1 | 13.8 MiB → 13.8 MiB |
| conn | components | B | 48.9 → 51.6 | 1.06× | 3.1 → 3.2 | 13.8 MiB → 13.9 MiB |
| conn | components | C | 47.7 → 50.2 | 1.05× | 3.3 → 3.3 | 13.8 MiB → 13.9 MiB |
| conn | grid | A | 7.9 → 7.5 | 0.96× | 1.8 → 1.7 | 9.2 MiB → 9.2 MiB |
| conn | grid | B | 33.7 → 35.0 | 1.04× | 2.7 → 2.8 | 11.3 MiB → 11.4 MiB |
| conn | grid | C | 34.0 → 35.9 | 1.06× | 2.5 → 3.0 | 11.3 MiB → 11.4 MiB |
| conn | hub | A | 13.0 → 12.1 | 0.93× | 2.4 → 2.2 | 11.9 MiB → 11.9 MiB |
| conn | hub | B | 47.8 → 50.2 | 1.05× | 3.8 → 3.7 | 12.8 MiB → 13.0 MiB |
| conn | hub | C | 47.8 → 52.5 | 1.10× | 3.5 → 4.3 | 12.8 MiB → 13.0 MiB |
| conn | ring | A | 11.6 → 11.5 | 0.99× | 2.3 → 2.2 | 13.8 MiB → 13.8 MiB |
| conn | ring | B | 48.7 → 47.5 | 0.98× | 3.4 → 3.4 | 13.8 MiB → 13.9 MiB |
| conn | ring | C | 50.8 → 49.0 | 0.96× | 3.5 → 3.4 | 13.8 MiB → 13.9 MiB |
| sssp | chain | A | 5.4 → 5.6 | 1.03× | 7.7 → 7.9 | 7.4 MiB → 7.4 MiB |
| sssp | chain | B | 46.7 → 49.8 | 1.07× | 10.4 → 10.8 | 14.8 MiB → 15.0 MiB |
| sssp | chain | C | 46.9 → 49.5 | 1.05× | 10.0 → 10.5 | 14.8 MiB → 15.0 MiB |
| sssp | components | A | 5.9 → 5.7 | 0.97× | 0.7 → 0.7 | 7.6 MiB → 7.6 MiB |
| sssp | components | B | 53.3 → 55.6 | 1.04× | 1.1 → 1.1 | 14.3 MiB → 14.5 MiB |
| sssp | components | C | 53.7 → 55.4 | 1.03× | 1.2 → 1.2 | 14.3 MiB → 14.5 MiB |
| sssp | grid | A | 5.7 → 5.6 | 0.98× | 5.3 → 5.3 | 7.4 MiB → 7.4 MiB |
| sssp | grid | B | 48.6 → 52.1 | 1.07× | 8.4 → 8.7 | 14.9 MiB → 15.0 MiB |
| sssp | grid | C | 50.8 → 50.8 | 1.00× | 8.5 → 8.6 | 14.9 MiB → 15.0 MiB |
| sssp | hub | A | 5.1 → 5.2 | 1.01× | 7.3 → 7.5 | 7.6 MiB → 7.6 MiB |
| sssp | hub | B | 63.4 → 64.3 | 1.01× | 11.4 → 12.6 | 15.1 MiB → 15.2 MiB |
| sssp | hub | C | 59.4 → 60.9 | 1.03× | 11.4 → 11.8 | 15.1 MiB → 15.2 MiB |
| sssp | ring | A | 5.8 → 5.6 | 0.97× | 7.2 → 7.5 | 7.6 MiB → 7.6 MiB |
| sssp | ring | B | 52.2 → 52.7 | 1.01× | 10.7 → 10.9 | 15.1 MiB → 15.2 MiB |
| sssp | ring | C | 51.3 → 53.3 | 1.04× | 11.4 → 10.9 | 15.1 MiB → 15.2 MiB |

<!-- BENCH compare-0.4-dynamic:END -->

<!-- BENCH standard-0.4:START -->
### Run `standard-20261222` — profile `standard`, method C policy `conservative`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator `gen-v1/splitmix64`, seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Logical edges of the generated graphs (requested 300,000): shortest paths (directed): ring 300,000, grid 292,884, components 300,000, hub 300,000, chain 290,000; connectivity (undirected): ring 300,000, grid 191,248, components 300,000, hub 256,035, chain 290,000.
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: every vertex of every scenario (unreachable included) compared with an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries; materialize = the list of vertices whose distance or canonical component label changed against the base version, with both values; the same list for every method, compared with the oracle outside timed blocks.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 71.53 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 61.33 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 11.22 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 59.40 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 195.67 over 500 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 706.7 KiB vs A 6.0 MiB (88.4% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 65.7 KiB vs A 6.1 MiB (98.9% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 257.8 KiB vs A 6.0 MiB (95.8% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 240.0 KiB vs A 6.1 MiB (96.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 280.6 KiB vs A 6.1 MiB (95.5% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.118% / 21.406% | 9,582 [9,500–9,622] | 10,652 [10,493–10,760] | 139 [137–145] | 454 (500) | incremental 500 | 77.02× | 0.90× |
| ring | delete | 0.051% / 19.846% | 9,620 [9,601–9,708] | 10,596 [10,540–10,758] | 10,616 [10,564–10,819] | 12,653 (500) | rebuild 500 | 1.00× | 0.90× |
| ring | global | 71.998% / 92.692% | 10,383 [10,250–10,404] | 11,425 [11,290–11,623] | 7,906 [7,843–7,988] | 9,974 (500) | incremental 500 | 1.46× | 0.90× |
| ring | local | 0.191% / 0.314% | 10,389 [10,313–10,424] | 10,702 [10,559–10,844] | 149 [149–153] | 185 (500) | incremental 500 | 71.53× | 0.97× |
| ring | mixed | 0.077% / 2.720% | 9,587 [9,440–9,732] | 10,564 [10,519–10,832] | 10,092 [10,044–10,199] | 12,297 (500) | incremental 240, rebuild 260 | 1.19× | 0.90× |
| ring | nonimproving | 0.000% / 0.000% | 10,602 [10,522–10,819] | 10,816 [10,767–10,886] | 113 [109–114] | 137 (500) | incremental 500 | 96.04× | 0.98× |
| grid | decrease | 0.257% / 42.530% | 7,619 [7,542–7,674] | 8,513 [8,398–8,640] | 136 [134–139] | 1,345 (500) | incremental 500 | 63.92× | 0.89× |
| grid | delete | 0.080% / 70.954% | 7,403 [7,328–7,477] | 8,472 [8,426–8,528] | 8,470 [8,333–8,521] | 10,244 (500) | rebuild 500 | 1.01× | 0.87× |
| grid | global | 97.824% / 99.992% | 8,561 [8,460–8,672] | 8,972 [8,953–9,043] | 9,048 [8,800–9,263] | 10,939 (500) | incremental 500 | 0.99× | 0.95× |
| grid | local | 0.194% / 0.296% | 8,475 [8,376–8,584] | 8,472 [8,428–8,559] | 141 [139–141] | 172 (500) | incremental 500 | 61.33× | 1.00× |
| grid | mixed | 0.082% / 11.342% | 7,450 [7,406–7,593] | 8,475 [8,430–8,895] | 185 [182–198] | 9,937 (500) | incremental 260, rebuild 240 | 44.64× | 0.87× |
| grid | nonimproving | 0.000% / 0.000% | 8,554 [8,404–8,575] | 8,570 [8,506–8,850] | 108 [107–110] | 133 (500) | incremental 500 | 80.75× | 0.98× |
| components | decrease | 0.002% / 0.640% | 2,942 [2,924–2,973] | 945 [905–1,004] | 82.3 [72.8–96.9] | 137 (500) | incremental 500 | 11.51× | 3.12× |
| components | delete | 0.008% / 2.466% | 3,000 [2,847–3,086] | 937 [905–997] | 928 [912–987] | 1,158 (500) | rebuild 500 | 1.00× | 3.14× |
| components | global | 3.792% / 5.480% | 3,225 [3,196–3,409] | 970 [901–1,097] | 466 [454–499] | 652 (500) | incremental 500 | 2.13× | 3.40× |
| components | local | 0.189% / 0.298% | 3,931 [3,756–3,979] | 886 [879–940] | 81.8 [75.4–94.3] | 120 (500) | incremental 500 | 11.22× | 4.29× |
| components | mixed | 0.064% / 0.114% | 3,046 [2,907–3,100] | 973 [907–984] | 145 [133–165] | 1,133 (500) | incremental 255, rebuild 245 | 6.31× | 3.13× |
| components | nonimproving | 0.000% / 0.000% | 3,942 [3,885–3,985] | 965 [925–1,053] | 76.0 [74.8–79.0] | 116 (500) | incremental 500 | 12.44× | 4.03× |
| hub | decrease | 0.012% / 5.858% | 9,139 [9,092–9,156] | 10,840 [10,598–10,974] | 147 [143–147] | 177 (500) | incremental 500 | 74.75× | 0.85× |
| hub | delete | 0.012% / 1.822% | 9,084 [8,986–9,213] | 10,778 [10,583–11,037] | 10,794 [10,584–10,880] | 12,550 (500) | rebuild 500 | 1.01× | 0.84× |
| hub | global | 10.109% / 52.952% | 9,298 [9,220–9,316] | 11,051 [10,835–11,220] | 2,114 [1,922–2,175] | 5,712 (500) | incremental 500 | 5.44× | 0.84× |
| hub | local | 0.064% / 0.074% | 9,333 [9,238–9,726] | 11,078 [10,821–11,188] | 186 [183–189] | 222 (500) | incremental 500 | 59.40× | 0.86× |
| hub | mixed | 0.024% / 0.032% | 9,088 [9,061–9,297] | 10,694 [10,625–11,014] | 186 [183–189] | 12,204 (500) | incremental 285, rebuild 215 | 56.32× | 0.85× |
| hub | nonimproving | 0.000% / 0.000% | 10,209 [10,017–10,276] | 11,035 [10,985–11,339] | 115 [114–116] | 142 (500) | incremental 500 | 96.32× | 0.93× |
| chain | decrease | 97.282% / 99.974% | 10,114 [10,033–10,188] | 9,949 [9,900–10,163] | 9,338 [9,306–9,471] | 10,610 (500) | incremental 500 | 1.08× | 1.01× |
| chain | delete | 90.654% / 99.956% | 10,059 [9,963–10,151] | 10,020 [9,913–10,174] | 10,077 [10,000–10,096] | 10,916 (500) | rebuild 500 | 1.00× | 1.00× |
| chain | global | 99.674% / 99.996% | 10,481 [10,329–10,490] | 10,189 [10,138–10,391] | 10,178 [10,019–10,205] | 11,392 (500) | incremental 500 | 1.01× | 1.02× |
| chain | local | 0.032% / 0.032% | 10,855 [10,820–10,962] | 10,012 [9,784–10,152] | 51.1 [50.6–51.5] | 58.6 (500) | incremental 500 | 195.67× | 1.09× |
| chain | mixed | 38.222% / 98.948% | 10,095 [10,076–10,130] | 9,980 [9,940–10,076] | 2,799 [2,609–2,997] | 10,756 (500) | incremental 265, rebuild 235 | 3.58× | 1.01× |
| chain | nonimproving | 0.000% / 0.000% | 11,266 [11,205–11,319] | 10,327 [10,097–10,515] | 109 [108–110] | 132 (500) | incremental 500 | 95.04× | 1.09× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 6,699 [6,333–6,980] | 3,160 [3,060–3,287] | 3,151 [3,099–3,239] | 3,747 (500) | rebuild 500 | 0.99× | 2.06× |
| ring | insert | n/a | 6,990 [6,920–7,129] | 3,266 [3,202–3,380] | 111 [107–113] | 142 (500) | incremental 500 | 30.20× | 2.14× |
| grid | delete | n/a | 5,198 [5,097–5,259] | 2,518 [2,502–2,593] | 2,537 [2,514–2,672] | 2,978 (500) | rebuild 500 | 1.00× | 2.03× |
| grid | insert | n/a | 5,359 [5,240–5,419] | 2,733 [2,611–2,890] | 99.3 [97.5–103] | 129 (500) | incremental 500 | 28.32× | 1.96× |
| components | delete | n/a | 6,665 [6,425–6,808] | 2,891 [2,817–3,064] | 2,891 [2,854–2,934] | 3,452 (500) | rebuild 500 | 0.99× | 2.19× |
| components | insert | n/a | 6,848 [6,808–6,993] | 3,274 [3,196–3,396] | 120 [118–122] | 152 (500) | incremental 500 | 27.77× | 2.10× |
| hub | delete | n/a | 6,471 [6,256–6,546] | 3,346 [3,265–3,392] | 3,384 [3,329–3,447] | 4,217 (500) | rebuild 500 | 0.99× | 1.87× |
| hub | insert | n/a | 7,112 [7,028–7,135] | 3,338 [3,274–3,455] | 113 [111–115] | 140 (500) | incremental 500 | 30.84× | 2.10× |
| chain | delete | n/a | 5,899 [5,853–5,928] | 2,269 [2,217–2,325] | 2,252 [2,246–2,306] | 2,563 (500) | rebuild 500 | 1.00× | 2.58× |
| chain | insert | n/a | 6,324 [6,262–6,385] | 2,768 [2,726–2,872] | 103 [102–114] | 135 (500) | incremental 500 | 26.89× | 2.24× |

#### Edits per scenario

- sssp / chain / decrease: 24–30 edits (median 28); 86 of 100 scenarios below the declared 30
- sssp / chain / local: 16–26 edits (median 21); 100 of 100 scenarios below the declared 30
- sssp / chain / mixed: 22–30 edits (median 27); 97 of 100 scenarios below the declared 30
- sssp / components / decrease: 26–30 edits (median 30); 39 of 100 scenarios below the declared 30
- sssp / components / mixed: 28–30 edits (median 30); 13 of 100 scenarios below the declared 30
- sssp / grid / decrease: 23–30 edits (median 28); 87 of 100 scenarios below the declared 30
- sssp / grid / mixed: 27–30 edits (median 29.5); 50 of 100 scenarios below the declared 30
- sssp / hub / decrease: 27–30 edits (median 30); 34 of 100 scenarios below the declared 30
- sssp / hub / mixed: 28–30 edits (median 30); 14 of 100 scenarios below the declared 30
- sssp / ring / decrease: 27–30 edits (median 30); 41 of 100 scenarios below the declared 30
- sssp / ring / mixed: 29–30 edits (median 30); 9 of 100 scenarios below the declared 30

These plans come from `gen-v1`, which dropped an edit draw that found no candidate: the scenarios of the cohorts above are not fixed-size.

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- conn / hub / delete: B/C = 0.99× (500 pairs)
- sssp / grid / global: B/C = 0.99× (500 pairs)
- conn / components / delete: B/C = 0.99× (500 pairs)
- conn / ring / delete: B/C = 0.99× (500 pairs)
- sssp / chain / delete: B/C = 1.00× (500 pairs)
- sssp / ring / delete: B/C = 1.00× (500 pairs)
- conn / grid / delete: B/C = 1.00× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 4,614 | 3.50 | 0.00 | 2,105 | 0.40 | 24.9 | 1,780 |
| conn | delete | B | 1.40 | 82.3 | 4.80 | 3,043 | 18.9 | 1,614 | 87.7 |
| conn | delete | C | 1.40 | 81.3 | 4.75 | 3,054 | 18.8 | 1,630 | 87.2 |
| conn | insert | A | 4,787 | 19.5 | 0.00 | 2,181 | 0.40 | 25.1 | 2,107 |
| conn | insert | B | 1.40 | 85.3 | 5.10 | 3,168 | 19.9 | 1,642 | 93.7 |
| conn | insert | C | 1.50 | 81.4 | 4.60 | 7.30 | 14.7 | 1,586 | 40.1 |
| sssp | decrease | A | 2,519 | 2.30 | 0.00 | 7,022 | 0.50 | 34.7 | 1,243 |
| sssp | decrease | B | 1.70 | 83.2 | 4.30 | 10,503 | 21.9 | 159 | 99.0 |
| sssp | decrease | C | 1.70 | 81.1 | 4.40 | 39.6 | 10.7 | 10.4 | 49.5 |
| sssp | delete | A | 2,525 | 1.60 | 0.00 | 7,070 | 0.50 | 33.9 | 1,243 |
| sssp | delete | B | 1.80 | 83.3 | 4.20 | 10,496 | 21.8 | 153 | 99.5 |
| sssp | delete | C | 1.80 | 84.4 | 4.10 | 10,511 | 21.4 | 152 | 100 |
| sssp | global | A | 2,615 | 7.60 | 0.00 | 7,673 | 0.50 | 556 | 1,326 |
| sssp | global | B | 1.90 | 92.7 | 5.20 | 11,301 | 21.8 | 1,864 | 125 |
| sssp | global | C | 1.90 | 92.4 | 5.00 | 7,781 | 21.4 | 1,797 | 111 |
| sssp | local | A | 3,183 | 6.30 | 0.00 | 7,202 | 0.50 | 35.5 | 1,611 |
| sssp | local | B | 1.70 | 82.3 | 4.10 | 10,585 | 21.9 | 162 | 97.1 |
| sssp | local | C | 1.70 | 80.0 | 4.40 | 52.9 | 10.6 | 14.6 | 51.4 |
| sssp | mixed | A | 2,520 | 5.50 | 0.00 | 7,017 | 0.50 | 34.1 | 1,240 |
| sssp | mixed | B | 1.80 | 88.3 | 7.70 | 10,474 | 21.9 | 153 | 101 |
| sssp | mixed | C | 1.80 | 87.2 | 8.10 | 10,011 | 15.6 | 144 | 95.0 |
| sssp | nonimproving | A | 3,349 | 8.80 | 0.00 | 7,255 | 0.60 | 32.9 | 1,692 |
| sssp | nonimproving | B | 1.70 | 86.6 | 6.00 | 10,690 | 22.1 | 142 | 109 |
| sssp | nonimproving | C | 1.80 | 82.8 | 5.80 | 11.8 | 10.6 | 0.30 | 46.7 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 7,012.4 [6,983.8–7,053.6] | 6,994.9 [6,988.8–7,125.7] | 2,806.9 [2,784.7–2,816.7] | 2.50× | 2.49× | 51.3 | 7,094.5 | 8 scenarios |
| sssp | grid | 600 | 5,827.9 [5,783.7–5,835.8] | 5,758.0 [5,717.6–5,831.5] | 2,654.7 [2,645.7–2,682.1] | 2.20× | 2.17× | 49.9 | 5,371.1 | 10 scenarios |
| sssp | components | 600 | 2,755.0 [2,699.0–2,767.8] | 677.7 [665.1–696.5] | 310.1 [309.3–326.7] | 8.88× | 2.19× | 51.5 | 4,160.1 | 13 scenarios |
| sssp | hub | 600 | 6,552.1 [6,505.4–6,570.4] | 7,007.2 [6,925.8–7,115.0] | 2,068.5 [2,037.8–2,072.1] | 3.17× | 3.39× | 60.5 | 7,572.1 | 8 scenarios |
| sssp | chain | 600 | 7,459.0 [7,408.5–7,505.7] | 7,034.0 [6,991.8–7,069.8] | 4,384.9 [4,357.7–4,416.3] | 1.70× | 1.60× | 48.8 | 5,204.4 | 10 scenarios |
| conn | ring | 200 | 1,757.9 [1,737.3–1,798.5] | 1,051.2 [1,036.5–1,078.2] | 724.3 [714.9–736.2] | 2.43× | 1.45× | 37.8 | 5,369.0 | 8 scenarios |
| conn | grid | 200 | 1,363.9 [1,346.8–1,383.0] | 922.7 [900.8–964.8] | 639.4 [630.2–656.6] | 2.13× | 1.44× | 28.9 | 3,764.0 | 8 scenarios |
| conn | components | 200 | 1,768.1 [1,749.7–1,830.9] | 1,052.7 [1,028.9–1,057.7] | 728.6 [726.0–733.1] | 2.43× | 1.44× | 40.0 | 5,402.9 | 8 scenarios |
| conn | hub | 200 | 1,705.8 [1,681.5–1,720.9] | 1,093.9 [1,073.9–1,104.8] | 755.0 [746.1–760.9] | 2.26× | 1.45× | 41.9 | 4,970.0 | 9 scenarios |
| conn | chain | 200 | 1,626.6 [1,618.8–1,635.1] | 914.1 [888.5–917.0] | 622.6 [618.6–625.6] | 2.61× | 1.47× | 34.9 | 5,196.1 | 7 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| conn | chain | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | chain | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | components | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | components | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | grid | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | grid | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | hub | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | hub | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | ring | B | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| conn | ring | C | 30 | 99.1% / 99.0% | 99.9% / 99.9% | n/a |
| sssp | chain | B | 90 | 99.2% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | chain | C | 90 | 99.2% / 99.0% | 99.9% / 99.9% | 3.2% / 0.0% |
| sssp | components | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | components | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 70.1% / 0.0% |
| sssp | grid | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | grid | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 95.9% / 0.0% |
| sssp | hub | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | hub | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 98.6% / 0.0% |
| sssp | ring | B | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | ring | C | 90 | 99.1% / 99.0% | 99.9% / 99.9% | 95.7% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 5,679 | 7,098 | 7.6 MiB | 51.0 MiB | 734.8 MiB | 6.1 MiB (100) | 928 B |
| sssp | ring | B | 52,695 | 10,998 | 15.2 MiB | 94.5 MiB | 142.3 MiB | 857.6 KiB (100) | 928 B |
| sssp | ring | C | 52,973 | 10,990 | 15.2 MiB | 94.5 MiB | 137.9 MiB | 280.6 KiB (100) | 928 B |
| sssp | grid | A | 5,754 | 5,346 | 7.4 MiB | 50.2 MiB | 728.0 MiB | 6.0 MiB (100) | 928 B |
| sssp | grid | B | 50,571 | 8,591 | 15.0 MiB | 92.6 MiB | 145.2 MiB | 856.0 KiB (100) | 928 B |
| sssp | grid | C | 51,878 | 9,765 | 15.0 MiB | 92.6 MiB | 143.5 MiB | 257.8 KiB (100) | 928 B |
| sssp | components | A | 5,676 | 690 | 7.6 MiB | 47.0 MiB | 732.4 MiB | 6.1 MiB (100) | 928 B |
| sssp | components | B | 55,176 | 1,174 | 14.5 MiB | 94.4 MiB | 94.5 MiB | 119.6 KiB (100) | 928 B |
| sssp | components | C | 56,688 | 1,181 | 14.5 MiB | 94.5 MiB | 94.5 MiB | 65.7 KiB (100) | 928 B |
| sssp | hub | A | 5,095 | 7,394 | 7.6 MiB | 48.6 MiB | 736.2 MiB | 6.1 MiB (100) | 928 B |
| sssp | hub | B | 62,755 | 11,946 | 15.2 MiB | 94.6 MiB | 146.0 MiB | 865.8 KiB (100) | 928 B |
| sssp | hub | C | 61,812 | 11,993 | 15.2 MiB | 94.4 MiB | 144.1 MiB | 240.0 KiB (100) | 928 B |
| sssp | chain | A | 5,823 | 7,871 | 7.4 MiB | 50.7 MiB | 722.5 MiB | 6.0 MiB (100) | 928 B |
| sssp | chain | B | 49,323 | 10,831 | 15.0 MiB | 91.8 MiB | 145.1 MiB | 850.7 KiB (100) | 928 B |
| sssp | chain | C | 51,686 | 10,759 | 15.0 MiB | 91.8 MiB | 143.7 MiB | 706.7 KiB (100) | 928 B |
| conn | ring | A | 11,502 | 2,270 | 13.8 MiB | 66.3 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | ring | B | 48,750 | 3,385 | 13.9 MiB | 105.6 MiB | 106.3 MiB | 471.7 KiB (100) | 928 B |
| conn | ring | C | 48,303 | 3,708 | 13.9 MiB | 105.6 MiB | 106.2 MiB | 257.1 KiB (100) | 928 B |
| conn | grid | A | 7,658 | 1,814 | 9.2 MiB | 48.9 MiB | 838.7 MiB | 7.2 MiB (100) | 928 B |
| conn | grid | B | 35,851 | 2,910 | 11.4 MiB | 75.7 MiB | 96.4 MiB | 467.6 KiB (100) | 928 B |
| conn | grid | C | 35,292 | 2,984 | 11.4 MiB | 75.7 MiB | 95.9 MiB | 252.9 KiB (100) | 928 B |
| conn | components | A | 11,702 | 2,199 | 13.8 MiB | 66.9 MiB | 1.2 GiB | 10.5 MiB (100) | 928 B |
| conn | components | B | 48,260 | 3,109 | 13.9 MiB | 105.6 MiB | 108.6 MiB | 471.9 KiB (100) | 928 B |
| conn | components | C | 50,750 | 3,293 | 13.9 MiB | 105.6 MiB | 105.6 MiB | 260.3 KiB (100) | 928 B |
| conn | hub | A | 11,707 | 2,479 | 11.9 MiB | 62.7 MiB | 1.0 GiB | 9.2 MiB (100) | 928 B |
| conn | hub | B | 50,430 | 3,749 | 13.0 MiB | 97.0 MiB | 106.2 MiB | 473.3 KiB (100) | 928 B |
| conn | hub | C | 52,521 | 3,586 | 13.0 MiB | 97.0 MiB | 105.4 MiB | 258.6 KiB (100) | 928 B |
| conn | chain | A | 10,630 | 1,580 | 13.3 MiB | 64.4 MiB | 1.1 GiB | 10.2 MiB (100) | 928 B |
| conn | chain | B | 45,621 | 2,515 | 13.7 MiB | 102.1 MiB | 106.0 MiB | 468.8 KiB (100) | 928 B |
| conn | chain | C | 44,706 | 2,365 | 13.7 MiB | 102.1 MiB | 105.2 MiB | 254.1 KiB (100) | 928 B |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

Retained bytes per sibling are what dropping only the retained siblings frees while the harness's per-scenario records stay allocated; bytes left after drop exclude those records (measured as the size of a copy).

<!-- BENCH standard-0.4:END -->

<!-- BENCH standard-0.4-dynamic:START -->
### Run `standard-20261222-dynamic` — profile `standard`, method C policy `dynamic`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator `gen-v1/splitmix64`, seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Logical edges of the generated graphs (requested 300,000): shortest paths (directed): ring 300,000, grid 292,884, components 300,000, hub 300,000, chain 290,000; connectivity (undirected): ring 300,000, grid 191,248, components 300,000, hub 256,035, chain 290,000.
- Processes: 180 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: every vertex of every scenario (unreachable included) compared with an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries; materialize = the list of vertices whose distance or canonical component label changed against the base version, with both values; the same list for every method, compared with the oracle outside timed blocks.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 71.30 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 62.37 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 10.86 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 59.69 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 199.60 over 500 pairs | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.118% / 21.406% | 9,650 [9,512–9,674] | 10,607 [10,537–10,786] | 139 [136–144] | 514 (500) | incremental 500 | 77.31× | 0.90× |
| ring | delete | 0.051% / 19.846% | 9,629 [9,595–9,672] | 10,611 [10,572–10,742] | 137 [136–142] | 286 (500) | incremental 500 | 77.58× | 0.90× |
| ring | global | 71.998% / 92.692% | 10,473 [10,331–10,568] | 11,420 [11,338–11,571] | 8,055 [7,912–8,164] | 10,265 (500) | incremental 500 | 1.44× | 0.91× |
| ring | local | 0.191% / 0.314% | 10,511 [10,358–10,645] | 10,645 [10,567–10,785] | 151 [150–155] | 184 (500) | incremental 500 | 71.30× | 0.98× |
| ring | mixed | 0.077% / 2.720% | 9,530 [9,519–9,696] | 10,535 [10,462–10,579] | 140 [138–144] | 174 (500) | incremental 500 | 75.99× | 0.91× |
| ring | nonimproving | 0.000% / 0.000% | 10,654 [10,555–10,805] | 10,731 [10,673–10,960] | 112 [112–113] | 134 (500) | incremental 500 | 96.51× | 0.98× |
| grid | decrease | 0.257% / 42.530% | 7,564 [7,507–7,630] | 8,428 [8,338–8,666] | 137 [132–141] | 1,359 (500) | incremental 500 | 63.06× | 0.89× |
| grid | delete | 0.080% / 70.954% | 7,409 [7,285–7,521] | 8,459 [8,370–8,558] | 141 [136–142] | 2,888 (500) | incremental 490, rebuild 10 | 60.91× | 0.88× |
| grid | global | 97.824% / 99.992% | 8,426 [8,322–8,439] | 8,937 [8,620–8,978] | 8,917 [8,795–9,102] | 10,544 (500) | incremental 500 | 0.99× | 0.95× |
| grid | local | 0.194% / 0.296% | 8,509 [8,361–8,684] | 8,520 [8,441–8,692] | 139 [139–142] | 170 (500) | incremental 500 | 62.37× | 0.99× |
| grid | mixed | 0.082% / 11.342% | 7,442 [7,299–7,589] | 8,435 [8,368–8,675] | 130 [126–130] | 214 (500) | incremental 500 | 66.34× | 0.87× |
| grid | nonimproving | 0.000% / 0.000% | 8,522 [8,479–8,590] | 8,624 [8,433–8,870] | 108 [107–109] | 132 (500) | incremental 500 | 80.81× | 0.99× |
| components | decrease | 0.002% / 0.640% | 2,949 [2,919–3,079] | 937 [903–974] | 83.0 [74.2–88.2] | 121 (500) | incremental 500 | 11.52× | 3.18× |
| components | delete | 0.008% / 2.466% | 3,005 [2,989–3,054] | 932 [898–951] | 79.5 [78.8–83.8] | 130 (500) | incremental 500 | 11.54× | 3.24× |
| components | global | 3.792% / 5.480% | 3,264 [3,113–3,345] | 978 [929–1,012] | 476 [470–498] | 660 (500) | incremental 500 | 2.10× | 3.35× |
| components | local | 0.189% / 0.298% | 3,841 [3,766–3,938] | 892 [880–928] | 82.2 [75.5–93.1] | 123 (500) | incremental 500 | 10.86× | 4.29× |
| components | mixed | 0.064% / 0.114% | 2,955 [2,937–3,045] | 928 [906–975] | 89.0 [84.3–104] | 133 (500) | incremental 500 | 10.29× | 3.19× |
| components | nonimproving | 0.000% / 0.000% | 3,970 [3,877–4,041] | 1,012 [915–1,086] | 76.1 [74.7–76.5] | 109 (500) | incremental 500 | 12.82× | 3.99× |
| hub | decrease | 0.012% / 5.858% | 9,075 [9,027–9,172] | 10,921 [10,734–11,385] | 145 [143–148] | 177 (500) | incremental 500 | 75.82× | 0.83× |
| hub | delete | 0.012% / 1.822% | 9,044 [8,949–9,259] | 10,687 [10,583–10,918] | 148 [147–149] | 182 (500) | incremental 500 | 72.71× | 0.85× |
| hub | global | 10.109% / 52.952% | 9,227 [9,132–9,312] | 11,109 [10,933–11,370] | 2,124 [1,977–2,143] | 5,619 (500) | incremental 500 | 5.45× | 0.83× |
| hub | local | 0.064% / 0.074% | 9,344 [9,260–9,483] | 11,013 [10,839–11,199] | 186 [182–186] | 222 (500) | incremental 500 | 59.69× | 0.85× |
| hub | mixed | 0.024% / 0.032% | 9,066 [9,021–9,153] | 10,700 [10,663–11,214] | 164 [161–166] | 190 (500) | incremental 500 | 66.10× | 0.85× |
| hub | nonimproving | 0.000% / 0.000% | 10,194 [10,168–10,290] | 10,995 [10,825–11,115] | 114 [114–116] | 141 (500) | incremental 500 | 96.79× | 0.93× |
| chain | decrease | 97.282% / 99.974% | 10,067 [10,040–10,119] | 9,971 [9,916–10,010] | 9,227 [9,171–9,294] | 10,232 (500) | incremental 500 | 1.09× | 1.00× |
| chain | delete | 90.654% / 99.956% | 10,031 [10,001–10,119] | 10,020 [9,913–10,127] | 11,427 [11,273–11,528] | 12,697 (500) | incremental 15, rebuild 485 | 0.88× | 1.00× |
| chain | global | 99.674% / 99.996% | 10,453 [10,319–10,498] | 10,180 [10,023–10,252] | 10,059 [9,977–10,210] | 10,922 (500) | incremental 500 | 1.01× | 1.02× |
| chain | local | 0.032% / 0.032% | 10,790 [10,725–10,812] | 9,875 [9,827–10,149] | 50.0 [49.2–50.4] | 59.8 (500) | incremental 500 | 199.60× | 1.08× |
| chain | mixed | 38.222% / 98.948% | 10,137 [10,092–10,308] | 9,972 [9,948–10,055] | 1,452 [1,431–1,543] | 6,759 (500) | incremental 480, rebuild 20 | 6.89× | 1.01× |
| chain | nonimproving | 0.000% / 0.000% | 11,248 [11,178–11,334] | 10,330 [10,169–10,364] | 107 [106–108] | 128 (500) | incremental 500 | 95.90× | 1.09× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 6,545 [6,408–6,728] | 3,149 [3,045–3,237] | 391 [379–398] | 456 (500) | incremental 500 | 8.13× | 2.02× |
| ring | insert | n/a | 6,988 [6,779–7,048] | 3,243 [3,152–3,271] | 110 [109–114] | 144 (500) | incremental 500 | 29.71× | 2.12× |
| grid | delete | n/a | 5,088 [5,033–5,230] | 2,537 [2,508–2,583] | 127 [124–131] | 157 (500) | incremental 500 | 20.38× | 2.00× |
| grid | insert | n/a | 5,316 [5,279–5,376] | 2,655 [2,605–2,812] | 101 [94.8–105] | 128 (500) | incremental 500 | 28.31× | 1.96× |
| components | delete | n/a | 6,363 [6,330–6,477] | 2,896 [2,854–2,933] | 347 [344–375] | 421 (500) | incremental 500 | 8.50× | 2.05× |
| components | insert | n/a | 6,898 [6,815–7,026] | 3,274 [3,187–3,363] | 120 [119–128] | 157 (500) | incremental 500 | 27.19× | 2.10× |
| hub | delete | n/a | 6,178 [6,130–6,567] | 3,307 [3,270–3,364] | 1,369 [1,356–1,395] | 1,581 (500) | incremental 500 | 2.45× | 1.83× |
| hub | insert | n/a | 7,155 [7,100–7,254] | 3,341 [3,275–3,454] | 114 [112–117] | 144 (500) | incremental 500 | 29.99× | 2.12× |
| chain | delete | n/a | 5,944 [5,839–6,072] | 2,256 [2,221–2,275] | 131 [130–135] | 157 (500) | incremental 500 | 17.48× | 2.60× |
| chain | insert | n/a | 6,340 [6,297–6,374] | 2,811 [2,706–2,839] | 106 [103–112] | 136 (500) | incremental 500 | 26.73× | 2.26× |

#### Edits per scenario

- sssp / chain / decrease: 24–30 edits (median 28); 86 of 100 scenarios below the declared 30
- sssp / chain / local: 16–26 edits (median 21); 100 of 100 scenarios below the declared 30
- sssp / chain / mixed: 22–30 edits (median 27); 97 of 100 scenarios below the declared 30
- sssp / components / decrease: 26–30 edits (median 30); 39 of 100 scenarios below the declared 30
- sssp / components / mixed: 28–30 edits (median 30); 13 of 100 scenarios below the declared 30
- sssp / grid / decrease: 23–30 edits (median 28); 87 of 100 scenarios below the declared 30
- sssp / grid / mixed: 27–30 edits (median 29.5); 50 of 100 scenarios below the declared 30
- sssp / hub / decrease: 27–30 edits (median 30); 34 of 100 scenarios below the declared 30
- sssp / hub / mixed: 28–30 edits (median 30); 14 of 100 scenarios below the declared 30
- sssp / ring / decrease: 27–30 edits (median 30); 41 of 100 scenarios below the declared 30
- sssp / ring / mixed: 29–30 edits (median 30); 9 of 100 scenarios below the declared 30

These plans come from `gen-v1`, which dropped an edit draw that found no candidate: the scenarios of the cohorts above are not fixed-size.

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / chain / delete: B/C = 0.88× (500 pairs)
- sssp / grid / global: B/C = 0.99× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 4,549 | 3.40 | 0.00 | 2,037 | 0.40 | 24.7 | 1,732 |
| conn | delete | B | 1.30 | 80.1 | 4.70 | 3,024 | 17.6 | 1,622 | 86.6 |
| conn | delete | C | 1.30 | 77.8 | 4.50 | 294 | 15.2 | 1,564 | 36.6 |
| conn | insert | A | 4,755 | 19.9 | 0.00 | 2,152 | 0.40 | 24.9 | 2,064 |
| conn | insert | B | 1.40 | 83.8 | 4.90 | 3,122 | 18.4 | 1,631 | 89.8 |
| conn | insert | C | 1.40 | 80.9 | 4.70 | 8.10 | 14.7 | 1,587 | 40.1 |
| sssp | decrease | A | 2,547 | 2.30 | 0.00 | 7,043 | 0.40 | 35.2 | 1,253 |
| sssp | decrease | B | 1.70 | 82.8 | 4.20 | 10,524 | 21.6 | 159 | 98.4 |
| sssp | decrease | C | 1.70 | 80.5 | 4.40 | 38.6 | 10.7 | 10.3 | 49.7 |
| sssp | delete | A | 2,524 | 1.60 | 0.00 | 7,041 | 0.40 | 34.3 | 1,248 |
| sssp | delete | B | 1.80 | 83.2 | 4.10 | 10,505 | 22.0 | 150 | 99.5 |
| sssp | delete | C | 1.70 | 80.3 | 4.40 | 38.7 | 10.4 | 5.50 | 47.1 |
| sssp | global | A | 2,651 | 7.40 | 0.00 | 7,690 | 0.40 | 564 | 1,384 |
| sssp | global | B | 1.80 | 92.2 | 5.10 | 11,314 | 21.4 | 1,859 | 124 |
| sssp | global | C | 1.80 | 92.4 | 5.20 | 7,912 | 21.5 | 1,796 | 111 |
| sssp | local | A | 3,264 | 6.50 | 0.00 | 7,240 | 0.50 | 36.0 | 1,668 |
| sssp | local | B | 1.80 | 82.4 | 4.10 | 10,550 | 21.9 | 162 | 98.4 |
| sssp | local | C | 1.80 | 80.2 | 4.60 | 53.1 | 10.5 | 14.7 | 51.4 |
| sssp | mixed | A | 2,510 | 5.40 | 0.00 | 6,988 | 0.40 | 33.8 | 1,247 |
| sssp | mixed | B | 1.70 | 87.2 | 7.60 | 10,398 | 21.6 | 152 | 99.8 |
| sssp | mixed | C | 1.80 | 85.8 | 8.05 | 33.0 | 10.6 | 7.80 | 50.3 |
| sssp | nonimproving | A | 3,358 | 8.70 | 0.00 | 7,276 | 0.50 | 33.1 | 1,700 |
| sssp | nonimproving | B | 1.70 | 86.9 | 6.10 | 10,644 | 21.9 | 142 | 109 |
| sssp | nonimproving | C | 1.80 | 82.5 | 5.80 | 11.9 | 10.6 | 0.30 | 46.2 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 7,067.2 [7,019.1–7,104.0] | 6,993.4 [6,967.0–7,026.2] | 1,144.9 [1,139.6–1,152.9] | 6.17× | 6.11× | 51.3 | 9,956.4 | 6 scenarios |
| sssp | grid | 600 | 5,811.9 [5,746.2–5,837.1] | 5,724.0 [5,699.6–5,795.3] | 1,377.7 [1,372.3–1,409.9] | 4.22× | 4.15× | 48.7 | 7,471.6 | 7 scenarios |
| sssp | components | 600 | 2,759.6 [2,725.5–2,784.4] | 672.8 [667.9–690.0] | 174.9 [174.7–180.3] | 15.77× | 3.85× | 50.2 | 4,391.4 | 12 scenarios |
| sssp | hub | 600 | 6,527.2 [6,504.3–6,554.5] | 6,980.5 [6,960.0–7,076.4] | 489.4 [479.8–499.0] | 13.34× | 14.26× | 61.0 | 10,173.3 | 7 scenarios |
| sssp | chain | 600 | 7,427.2 [7,411.0–7,455.1] | 7,029.4 [6,996.4–7,065.6] | 4,116.8 [4,084.9–4,133.0] | 1.80× | 1.71× | 46.4 | 5,593.3 | 9 scenarios |
| conn | ring | 200 | 1,739.7 [1,708.9–1,761.6] | 1,047.9 [1,032.7–1,067.4] | 430.3 [424.0–432.3] | 4.04× | 2.44× | 38.7 | 6,745.2 | 6 scenarios |
| conn | grid | 200 | 1,343.3 [1,342.1–1,365.1] | 918.2 [898.1–932.2] | 389.2 [382.0–389.8] | 3.45× | 2.36× | 29.6 | 4,918.3 | 7 scenarios |
| conn | components | 200 | 1,736.6 [1,722.7–1,797.0] | 1,055.1 [1,036.1–1,058.0] | 458.1 [449.3–472.7] | 3.79× | 2.30× | 39.8 | 6,591.2 | 7 scenarios |
| conn | hub | 200 | 1,708.7 [1,670.6–1,724.1] | 1,091.4 [1,062.9–1,099.9] | 541.1 [524.5–544.3] | 3.16× | 2.02× | 42.4 | 6,060.7 | 7 scenarios |
| conn | chain | 200 | 1,611.5 [1,601.7–1,652.7] | 904.4 [895.3–916.8] | 402.7 [398.8–404.7] | 4.00× | 2.25× | 36.0 | 6,236.9 | 6 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 5,622 | 7,541 | 7.6 MiB | 51.2 MiB | n/a | n/a | 896 B |
| sssp | ring | B | 52,663 | 10,897 | 15.2 MiB | 94.4 MiB | n/a | n/a | 896 B |
| sssp | ring | C | 53,329 | 10,918 | 15.2 MiB | 94.5 MiB | n/a | n/a | 896 B |
| sssp | grid | A | 5,568 | 5,303 | 7.4 MiB | 50.2 MiB | n/a | n/a | 896 B |
| sssp | grid | B | 52,130 | 8,731 | 15.0 MiB | 92.5 MiB | n/a | n/a | 896 B |
| sssp | grid | C | 50,818 | 8,632 | 15.0 MiB | 92.6 MiB | n/a | n/a | 896 B |
| sssp | components | A | 5,701 | 700 | 7.6 MiB | 47.7 MiB | n/a | n/a | 896 B |
| sssp | components | B | 55,629 | 1,148 | 14.5 MiB | 94.4 MiB | n/a | n/a | 896 B |
| sssp | components | C | 55,442 | 1,156 | 14.5 MiB | 94.4 MiB | n/a | n/a | 896 B |
| sssp | hub | A | 5,172 | 7,459 | 7.6 MiB | 48.8 MiB | n/a | n/a | 896 B |
| sssp | hub | B | 64,256 | 12,590 | 15.2 MiB | 94.6 MiB | n/a | n/a | 896 B |
| sssp | hub | C | 60,936 | 11,833 | 15.2 MiB | 94.6 MiB | n/a | n/a | 896 B |
| sssp | chain | A | 5,595 | 7,905 | 7.4 MiB | 50.8 MiB | n/a | n/a | 896 B |
| sssp | chain | B | 49,832 | 10,757 | 15.0 MiB | 91.8 MiB | n/a | n/a | 896 B |
| sssp | chain | C | 49,478 | 10,464 | 15.0 MiB | 91.8 MiB | n/a | n/a | 896 B |
| conn | ring | A | 11,478 | 2,240 | 13.8 MiB | 66.0 MiB | n/a | n/a | 896 B |
| conn | ring | B | 47,507 | 3,430 | 13.9 MiB | 105.6 MiB | n/a | n/a | 896 B |
| conn | ring | C | 48,974 | 3,443 | 13.9 MiB | 105.6 MiB | n/a | n/a | 896 B |
| conn | grid | A | 7,527 | 1,749 | 9.2 MiB | 49.0 MiB | n/a | n/a | 896 B |
| conn | grid | B | 35,004 | 2,812 | 11.4 MiB | 75.7 MiB | n/a | n/a | 896 B |
| conn | grid | C | 35,902 | 3,014 | 11.4 MiB | 75.7 MiB | n/a | n/a | 896 B |
| conn | components | A | 11,456 | 2,073 | 13.8 MiB | 67.3 MiB | n/a | n/a | 896 B |
| conn | components | B | 51,627 | 3,158 | 13.9 MiB | 105.8 MiB | n/a | n/a | 896 B |
| conn | components | C | 50,206 | 3,260 | 13.9 MiB | 105.6 MiB | n/a | n/a | 896 B |
| conn | hub | A | 12,143 | 2,232 | 11.9 MiB | 63.0 MiB | n/a | n/a | 896 B |
| conn | hub | B | 50,191 | 3,662 | 13.0 MiB | 97.0 MiB | n/a | n/a | 896 B |
| conn | hub | C | 52,471 | 4,341 | 13.0 MiB | 97.0 MiB | n/a | n/a | 896 B |
| conn | chain | A | 10,440 | 1,530 | 13.3 MiB | 64.6 MiB | n/a | n/a | 896 B |
| conn | chain | B | 43,844 | 2,477 | 13.7 MiB | 102.1 MiB | n/a | n/a | 896 B |
| conn | chain | C | 45,554 | 2,531 | 13.7 MiB | 102.2 MiB | n/a | n/a | 896 B |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

Retained bytes per sibling are what dropping only the retained siblings frees while the harness's per-scenario records stay allocated; bytes left after drop exclude those records (measured as the size of a copy).

<!-- BENCH standard-0.4-dynamic:END -->

### 0.2.0 runs

The runs of 0.2.0, which items 1–7 of the [Findings](#findings) describe.

<!-- BENCH standard:START -->
### Run `standard-20261221` — profile `standard`, method C policy `conservative`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 64.06 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 56.10 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 11.66 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 60.06 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 219.63 over 500 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 734.6 KiB vs A 6.0 MiB (88.0% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 99.6 KiB vs A 6.1 MiB (98.4% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 291.7 KiB vs A 6.0 MiB (95.3% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 408.1 KiB vs A 6.1 MiB (93.5% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 318.0 KiB vs A 6.1 MiB (94.9% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.118% / 21.406% | 9,505 [9,338–9,695] | 10,864 [10,568–11,317] | 160 [157–179] | 549 (500) | incremental 500 | 67.27× | 0.87× |
| ring | delete | 0.051% / 19.846% | 9,576 [9,367–9,610] | 10,799 [10,483–11,169] | 10,692 [10,590–11,206] | 12,656 (500) | rebuild 500 | 1.01× | 0.87× |
| ring | global | 71.998% / 92.692% | 10,292 [10,223–10,374] | 11,432 [11,290–12,055] | 8,725 [8,622–9,348] | 10,968 (500) | incremental 500 | 1.36× | 0.88× |
| ring | local | 0.191% / 0.314% | 10,415 [10,380–10,552] | 10,759 [10,625–11,477] | 169 [167–191] | 209 (500) | incremental 500 | 64.06× | 0.94× |
| ring | mixed | 0.077% / 2.720% | 9,501 [9,374–9,623] | 10,743 [10,497–11,318] | 10,231 [10,135–10,745] | 12,070 (500) | incremental 240, rebuild 260 | 1.19× | 0.87× |
| ring | nonimproving | 0.000% / 0.000% | 10,536 [10,448–10,563] | 10,701 [10,558–11,679] | 137 [135–152] | 182 (500) | incremental 500 | 78.72× | 0.96× |
| grid | decrease | 0.257% / 42.530% | 7,454 [7,238–7,733] | 8,323 [8,252–9,035] | 145 [144–148] | 1,546 (500) | incremental 500 | 59.38× | 0.88× |
| grid | delete | 0.080% / 70.954% | 7,272 [7,148–7,387] | 8,460 [8,150–9,174] | 8,323 [8,188–8,811] | 10,127 (500) | rebuild 500 | 1.03× | 0.85× |
| grid | global | 97.824% / 99.992% | 8,411 [8,346–8,510] | 8,580 [8,477–9,600] | 9,850 [9,790–9,966] | 11,458 (500) | incremental 500 | 0.90× | 0.94× |
| grid | local | 0.194% / 0.296% | 8,302 [8,173–8,361] | 8,399 [8,177–9,130] | 154 [153–157] | 189 (500) | incremental 500 | 56.10× | 0.96× |
| grid | mixed | 0.082% / 11.342% | 7,238 [7,048–7,401] | 8,447 [8,231–9,030] | 208 [200–246] | 9,200 (500) | incremental 260, rebuild 240 | 39.98× | 0.84× |
| grid | nonimproving | 0.000% / 0.000% | 8,309 [8,234–8,636] | 8,436 [8,240–9,166] | 126 [124–129] | 149 (500) | incremental 500 | 68.53× | 0.97× |
| components | decrease | 0.002% / 0.640% | 2,921 [2,812–2,930] | 981 [918–1,003] | 98.0 [93.5–110] | 138 (500) | incremental 500 | 9.88× | 2.99× |
| components | delete | 0.008% / 2.466% | 2,928 [2,837–2,942] | 984 [960–993] | 971 [940–1,058] | 1,225 (500) | rebuild 500 | 1.00× | 2.97× |
| components | global | 3.792% / 5.480% | 3,129 [3,096–3,255] | 968 [958–1,016] | 500 [487–542] | 681 (500) | incremental 500 | 2.01× | 3.24× |
| components | local | 0.189% / 0.298% | 3,899 [3,812–3,971] | 904 [864–1,084] | 79.2 [76.2–88.5] | 116 (500) | incremental 500 | 11.66× | 4.15× |
| components | mixed | 0.064% / 0.114% | 2,847 [2,832–2,914] | 962 [946–1,068] | 161 [143–203] | 1,167 (500) | incremental 255, rebuild 245 | 5.57× | 2.92× |
| components | nonimproving | 0.000% / 0.000% | 3,888 [3,839–3,925] | 988 [982–1,083] | 102 [101–107] | 141 (500) | incremental 500 | 9.76× | 3.83× |
| hub | decrease | 0.012% / 5.858% | 9,146 [9,052–9,239] | 10,532 [10,359–10,833] | 148 [146–162] | 193 (500) | incremental 500 | 70.67× | 0.86× |
| hub | delete | 0.012% / 1.822% | 9,071 [9,000–9,223] | 10,564 [10,440–10,868] | 10,628 [10,429–11,436] | 13,115 (500) | rebuild 500 | 1.00× | 0.85× |
| hub | global | 10.109% / 52.952% | 9,145 [8,954–9,170] | 10,560 [10,441–10,674] | 2,153 [2,103–2,231] | 6,037 (500) | incremental 500 | 4.94× | 0.86× |
| hub | local | 0.064% / 0.074% | 9,358 [9,099–9,763] | 10,625 [10,384–10,856] | 175 [173–194] | 216 (500) | incremental 500 | 60.06× | 0.88× |
| hub | mixed | 0.024% / 0.032% | 9,100 [8,935–9,151] | 10,606 [10,557–10,768] | 189 [181–228] | 12,173 (500) | incremental 285, rebuild 215 | 52.79× | 0.85× |
| hub | nonimproving | 0.000% / 0.000% | 10,197 [10,005–10,426] | 10,786 [10,656–10,849] | 134 [131–154] | 176 (500) | incremental 500 | 78.35× | 0.94× |
| chain | decrease | 97.282% / 99.974% | 9,883 [9,816–9,974] | 9,964 [9,927–10,072] | 10,966 [10,872–10,972] | 12,372 (500) | incremental 500 | 0.91× | 0.99× |
| chain | delete | 90.654% / 99.956% | 9,871 [9,788–9,998] | 9,939 [9,861–10,018] | 10,004 [9,923–10,125] | 10,810 (500) | rebuild 500 | 0.99× | 0.99× |
| chain | global | 99.674% / 99.996% | 10,355 [10,088–10,633] | 10,253 [10,002–10,394] | 12,632 [12,579–12,693] | 13,483 (500) | incremental 500 | 0.81× | 1.01× |
| chain | local | 0.032% / 0.032% | 10,673 [10,610–10,861] | 9,892 [9,777–9,990] | 45.0 [44.4–45.8] | 56.3 (500) | incremental 500 | 219.63× | 1.08× |
| chain | mixed | 38.222% / 98.948% | 9,927 [9,922–10,044] | 9,968 [9,921–10,067] | 3,305 [3,137–3,415] | 10,585 (500) | incremental 265, rebuild 235 | 3.03× | 1.00× |
| chain | nonimproving | 0.000% / 0.000% | 11,102 [10,975–11,140] | 10,147 [10,019–10,253] | 133 [131–133] | 161 (500) | incremental 500 | 77.25× | 1.09× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 6,650 [5,653–7,115] | 3,139 [2,831–3,510] | 2,975 [2,956–3,448] | 3,873 (500) | rebuild 500 | 1.01× | 2.05× |
| ring | insert | n/a | 7,013 [6,861–7,559] | 3,116 [3,046–3,544] | 125 [120–131] | 163 (500) | incremental 500 | 26.38× | 2.17× |
| grid | delete | n/a | 5,341 [5,045–5,395] | 2,352 [2,305–2,692] | 2,450 [2,296–2,642] | 2,962 (500) | rebuild 500 | 1.00× | 2.13× |
| grid | insert | n/a | 5,524 [5,338–5,553] | 2,567 [2,493–2,801] | 114 [106–119] | 146 (500) | incremental 500 | 23.44× | 2.06× |
| components | delete | n/a | 6,753 [6,632–6,960] | 3,453 [2,744–3,612] | 2,945 [2,813–3,499] | 3,899 (500) | rebuild 500 | 1.04× | 1.99× |
| components | insert | n/a | 7,168 [7,040–7,380] | 3,505 [3,008–3,625] | 126 [125–135] | 166 (500) | incremental 500 | 26.39× | 2.10× |
| hub | delete | n/a | 6,398 [5,888–6,538] | 3,299 [3,090–3,895] | 3,252 [3,100–3,900] | 4,441 (500) | rebuild 500 | 0.99× | 1.84× |
| hub | insert | n/a | 7,360 [7,050–7,482] | 3,605 [3,194–3,776] | 124 [116–131] | 171 (500) | incremental 500 | 29.23× | 2.06× |
| chain | delete | n/a | 5,922 [5,802–5,954] | 2,145 [2,093–2,188] | 2,150 [2,133–2,184] | 2,409 (500) | rebuild 500 | 0.99× | 2.73× |
| chain | insert | n/a | 6,470 [6,384–6,734] | 2,765 [2,565–2,823] | 126 [115–132] | 159 (500) | incremental 500 | 22.07× | 2.40× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / chain / global: B/C = 0.81× (500 pairs)
- sssp / grid / global: B/C = 0.90× (500 pairs)
- sssp / chain / decrease: B/C = 0.91× (500 pairs)
- conn / hub / delete: B/C = 0.99× (500 pairs)
- sssp / chain / delete: B/C = 0.99× (500 pairs)
- conn / chain / delete: B/C = 0.99× (500 pairs)
- sssp / hub / delete: B/C = 1.00× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

Materialization: **Not matched across methods in this run** (raw data from before the harness materialized the same output for every method): method A compared every distance or component label with the base version, B and C built the index diff (shortest paths) or only read the component count (connectivity). The materialize column and the workflow totals below therefore do not measure equal work; branch→probe is unaffected.

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 4,633 | 3.70 | 0.00 | 2,169 | 0.30 | 14.2 | 1,837 |
| conn | delete | B | 1.30 | 88.8 | 4.40 | 3,088 | 22.8 | 0.00 | 95.4 |
| conn | delete | C | 1.30 | 88.5 | 4.80 | 3,064 | 22.1 | 0.00 | 97.2 |
| conn | insert | A | 4,761 | 20.3 | 0.00 | 2,265 | 0.40 | 13.9 | 2,025 |
| conn | insert | B | 1.30 | 99.2 | 4.60 | 3,164 | 23.6 | 0.00 | 101 |
| conn | insert | C | 1.40 | 95.9 | 4.50 | 7.70 | 14.6 | 0.00 | 54.9 |
| sssp | decrease | A | 2,454 | 2.30 | 0.00 | 7,028 | 0.50 | 27.0 | 1,231 |
| sssp | decrease | B | 1.50 | 105 | 4.40 | 10,801 | 21.0 | 161 | 131 |
| sssp | decrease | C | 1.40 | 101 | 4.50 | 40.5 | 10.6 | 11.6 | 81.3 |
| sssp | delete | A | 2,439 | 1.50 | 0.00 | 7,038 | 0.50 | 27.1 | 1,236 |
| sssp | delete | B | 1.50 | 106 | 4.50 | 10,753 | 20.8 | 152 | 130 |
| sssp | delete | C | 1.50 | 104 | 4.60 | 10,656 | 20.6 | 152 | 130 |
| sssp | global | A | 2,470 | 7.40 | 0.00 | 7,729 | 0.40 | 26.5 | 1,272 |
| sssp | global | B | 1.40 | 118 | 4.50 | 11,440 | 20.9 | 2,130 | 142 |
| sssp | global | C | 1.40 | 114 | 4.60 | 8,686 | 20.5 | 2,063 | 129 |
| sssp | local | A | 3,186 | 6.50 | 0.00 | 7,231 | 0.50 | 28.1 | 1,656 |
| sssp | local | B | 1.50 | 105 | 4.40 | 10,912 | 21.1 | 164 | 128 |
| sssp | local | C | 1.50 | 101 | 4.30 | 54.4 | 10.4 | 16.5 | 80.2 |
| sssp | mixed | A | 2,426 | 5.40 | 0.00 | 7,069 | 0.40 | 26.7 | 1,230 |
| sssp | mixed | B | 1.50 | 114 | 8.60 | 10,773 | 20.9 | 155 | 132 |
| sssp | mixed | C | 1.50 | 110 | 8.70 | 10,057 | 16.1 | 145 | 120 |
| sssp | nonimproving | A | 3,282 | 8.50 | 0.00 | 7,240 | 0.50 | 27.8 | 1,690 |
| sssp | nonimproving | B | 1.50 | 117 | 4.80 | 10,893 | 21.1 | 145 | 137 |
| sssp | nonimproving | C | 1.50 | 111 | 4.90 | 10.2 | 10.7 | 0.40 | 80.4 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

Not a like-for-like total: the materialization of this run's raw data differs per method (see the phase breakdown).

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 6,942.5 [6,872.3–6,959.5] | 7,049.2 [6,965.5–7,396.4] | 2,914.7 [2,903.9–3,059.1] | 2.38× | 2.42× | 45.2 | 6,795.1 | 7 scenarios |
| sssp | grid | 600 | 5,638.6 [5,588.0–5,780.2] | 5,667.2 [5,561.9–6,091.1] | 2,720.6 [2,713.1–2,800.2] | 2.07× | 2.08× | 42.8 | 4,937.6 | 9 scenarios |
| sssp | components | 600 | 2,716.4 [2,673.6–2,761.2] | 688.1 [680.6–739.8] | 330.4 [325.5–346.1] | 8.22× | 2.08× | 43.7 | 4,049.7 | 11 scenarios |
| sssp | hub | 600 | 6,559.1 [6,494.3–6,615.3] | 6,855.6 [6,803.7–6,928.3] | 2,077.0 [2,052.7–2,225.6] | 3.16× | 3.30× | 58.8 | 7,569.0 | 8 scenarios |
| sssp | chain | 600 | 7,131.8 [7,098.3–7,181.0] | 7,105.3 [6,985.9–7,269.6] | 4,901.8 [4,842.4–4,926.8] | 1.45× | 1.45× | 39.5 | 3,781.8 | 11 scenarios |
| conn | ring | 200 | 1,733.6 [1,674.7–1,915.5] | 706.0 [657.4–779.6] | 375.5 [372.8–432.6] | 4.62× | 1.88× | 33.5 | 6,962.6 | 5 scenarios |
| conn | grid | 200 | 1,398.4 [1,360.1–1,414.7] | 553.8 [535.7–611.5] | 308.3 [287.0–329.6] | 4.54× | 1.80× | 25.4 | 5,577.2 | 5 scenarios |
| conn | components | 200 | 1,797.8 [1,786.7–1,863.0] | 781.2 [653.1–808.5] | 374.3 [360.6–438.9] | 4.80× | 2.09× | 35.5 | 7,285.5 | 5 scenarios |
| conn | hub | 200 | 1,780.3 [1,653.7–1,791.4] | 796.5 [709.1–851.6] | 442.8 [387.8–478.5] | 4.02× | 1.80× | 37.9 | 6,988.7 | 6 scenarios |
| conn | chain | 200 | 1,642.3 [1,613.9–1,651.6] | 563.7 [536.3–566.9] | 289.0 [281.3–291.0] | 5.68× | 1.95× | 30.1 | 6,921.6 | 5 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| conn | chain | B | 30 | 96.6% / 96.2% | 99.9% / 99.9% | n/a |
| conn | chain | C | 30 | 96.6% / 96.2% | 99.9% / 99.9% | n/a |
| conn | components | B | 30 | 96.3% / 96.2% | 99.9% / 99.9% | n/a |
| conn | components | C | 30 | 96.3% / 96.2% | 99.9% / 99.9% | n/a |
| conn | grid | B | 30 | 96.4% / 96.2% | 99.9% / 99.9% | n/a |
| conn | grid | C | 30 | 96.4% / 96.2% | 99.9% / 99.9% | n/a |
| conn | hub | B | 30 | 96.4% / 96.2% | 99.9% / 99.9% | n/a |
| conn | hub | C | 30 | 96.4% / 96.2% | 99.9% / 99.9% | n/a |
| conn | ring | B | 30 | 96.4% / 96.2% | 99.9% / 99.9% | n/a |
| conn | ring | C | 30 | 96.4% / 96.2% | 99.9% / 99.9% | n/a |
| sssp | chain | B | 90 | 97.3% / 96.2% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | chain | C | 90 | 97.3% / 96.2% | 99.9% / 99.9% | 3.2% / 0.0% |
| sssp | components | B | 90 | 96.5% / 96.2% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | components | C | 90 | 96.5% / 96.2% | 99.9% / 99.9% | 70.1% / 0.0% |
| sssp | grid | B | 90 | 96.7% / 96.2% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | grid | C | 90 | 96.7% / 96.2% | 99.9% / 99.9% | 95.9% / 0.0% |
| sssp | hub | B | 90 | 96.6% / 96.2% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | hub | C | 90 | 96.6% / 96.2% | 99.9% / 99.9% | 98.6% / 0.0% |
| sssp | ring | B | 90 | 96.4% / 96.2% | 99.9% / 99.9% | 0.0% / 0.0% |
| sssp | ring | C | 90 | 96.4% / 96.2% | 99.9% / 99.9% | 95.7% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 5,395 | 7,404 | 7.6 MiB | 46.2 MiB | 730.8 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | ring | B | 47,785 | 11,496 | 15.1 MiB | 74.2 MiB | 145.6 MiB | 894.9 KiB (100) | 347.9 KiB |
| sssp | ring | C | 46,867 | 11,351 | 15.1 MiB | 74.2 MiB | 141.5 MiB | 318.0 KiB (100) | 353.4 KiB |
| sssp | grid | A | 5,197 | 5,087 | 7.4 MiB | 45.0 MiB | 718.9 MiB | 6.0 MiB (100) | 213.3 KiB |
| sssp | grid | B | 45,545 | 9,147 | 14.9 MiB | 72.5 MiB | 144.9 MiB | 891.0 KiB (100) | 347.9 KiB |
| sssp | grid | C | 44,385 | 8,695 | 14.9 MiB | 72.5 MiB | 145.7 MiB | 291.7 KiB (100) | 353.4 KiB |
| sssp | components | A | 5,354 | 692 | 7.6 MiB | 45.9 MiB | 730.8 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | components | B | 49,928 | 1,359 | 14.3 MiB | 74.3 MiB | 74.3 MiB | 156.8 KiB (100) | 347.9 KiB |
| sssp | components | C | 48,392 | 1,256 | 14.3 MiB | 74.2 MiB | 74.3 MiB | 99.6 KiB (100) | 353.4 KiB |
| sssp | hub | A | 4,968 | 7,457 | 7.6 MiB | 47.3 MiB | 735.4 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | hub | B | 53,918 | 10,460 | 15.1 MiB | 74.4 MiB | 159.5 MiB | 996.6 KiB (100) | 347.9 KiB |
| sssp | hub | C | 59,000 | 12,151 | 15.1 MiB | 74.2 MiB | 155.2 MiB | 408.1 KiB (100) | 353.4 KiB |
| sssp | chain | A | 5,436 | 7,609 | 7.4 MiB | 44.5 MiB | 713.7 MiB | 6.0 MiB (100) | 213.3 KiB |
| sssp | chain | B | 43,558 | 10,280 | 14.8 MiB | 71.9 MiB | 145.3 MiB | 881.2 KiB (100) | 347.9 KiB |
| sssp | chain | C | 42,426 | 10,140 | 14.8 MiB | 72.1 MiB | 147.8 MiB | 734.6 KiB (100) | 353.4 KiB |
| conn | ring | A | 11,508 | 2,454 | 13.8 MiB | 65.9 MiB | 1.2 GiB | 10.5 MiB (100) | 211.1 KiB |
| conn | ring | B | 44,609 | 3,334 | 13.8 MiB | 85.1 MiB | 109.8 MiB | 510.1 KiB (100) | 217.2 KiB |
| conn | ring | C | 44,407 | 3,214 | 13.8 MiB | 85.1 MiB | 109.5 MiB | 295.4 KiB (100) | 222.7 KiB |
| conn | grid | A | 7,402 | 1,776 | 9.2 MiB | 48.6 MiB | 838.0 MiB | 7.2 MiB (100) | 211.1 KiB |
| conn | grid | B | 32,293 | 2,898 | 11.3 MiB | 62.5 MiB | 98.6 MiB | 504.2 KiB (100) | 217.2 KiB |
| conn | grid | C | 31,449 | 2,774 | 11.3 MiB | 62.5 MiB | 97.5 MiB | 289.6 KiB (100) | 222.7 KiB |
| conn | components | A | 11,031 | 2,366 | 13.8 MiB | 65.5 MiB | 1.2 GiB | 10.5 MiB (100) | 211.1 KiB |
| conn | components | B | 47,824 | 3,836 | 13.8 MiB | 85.2 MiB | 110.1 MiB | 510.2 KiB (100) | 217.2 KiB |
| conn | components | C | 44,926 | 3,310 | 13.8 MiB | 85.2 MiB | 109.6 MiB | 298.7 KiB (100) | 222.7 KiB |
| conn | hub | A | 11,955 | 2,463 | 11.9 MiB | 62.3 MiB | 1.0 GiB | 9.2 MiB (100) | 211.1 KiB |
| conn | hub | B | 46,564 | 4,168 | 12.8 MiB | 79.5 MiB | 112.7 MiB | 540.7 KiB (100) | 217.2 KiB |
| conn | hub | C | 48,373 | 3,834 | 12.8 MiB | 79.5 MiB | 112.5 MiB | 326.0 KiB (100) | 222.7 KiB |
| conn | chain | A | 10,000 | 1,540 | 13.3 MiB | 64.4 MiB | 1.1 GiB | 10.2 MiB (100) | 211.1 KiB |
| conn | chain | B | 38,978 | 2,340 | 13.6 MiB | 82.3 MiB | 108.7 MiB | 503.9 KiB (100) | 217.2 KiB |
| conn | chain | C | 39,366 | 2,286 | 13.6 MiB | 82.3 MiB | 107.1 MiB | 289.3 KiB (100) | 222.7 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH standard:END -->

The dynamic-policy run repeats the stream family with method C advancing under
`policy="dynamic"`; methods A and B do not depend on the policy and were measured again in the
same run, so the ratios are paired as above.

<!-- BENCH standard-dynamic:START -->
### Run `standard-20261221-dynamic` — profile `standard`, method C policy `dynamic`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Processes: 180 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 63.12 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 54.44 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 11.60 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 60.65 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 227.38 over 500 pairs | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.118% / 21.406% | 9,496 [9,451–9,562] | 10,709 [10,628–10,840] | 160 [157–171] | 521 (500) | incremental 500 | 66.48× | 0.89× |
| ring | delete | 0.051% / 19.846% | 9,469 [9,367–9,582] | 10,642 [10,489–10,923] | 159 [156–168] | 305 (500) | incremental 500 | 67.23× | 0.88× |
| ring | global | 71.998% / 92.692% | 10,400 [10,316–10,503] | 11,413 [11,282–11,706] | 8,750 [8,686–9,182] | 10,992 (500) | incremental 500 | 1.33× | 0.90× |
| ring | local | 0.191% / 0.314% | 10,418 [10,324–10,661] | 10,716 [10,629–10,948] | 171 [167–194] | 227 (500) | incremental 500 | 63.12× | 0.97× |
| ring | mixed | 0.077% / 2.720% | 9,461 [9,408–9,597] | 10,628 [10,573–10,908] | 164 [161–175] | 208 (500) | incremental 500 | 65.40× | 0.88× |
| ring | nonimproving | 0.000% / 0.000% | 10,533 [10,429–10,750] | 10,720 [10,678–10,866] | 137 [136–151] | 164 (500) | incremental 500 | 77.79× | 0.98× |
| grid | decrease | 0.257% / 42.530% | 7,318 [7,198–7,521] | 8,321 [8,167–8,471] | 152 [143–156] | 1,466 (500) | incremental 500 | 56.56× | 0.88× |
| grid | delete | 0.080% / 70.954% | 7,217 [7,215–7,300] | 8,325 [8,209–8,567] | 150 [144–160] | 2,796 (500) | incremental 490, rebuild 10 | 54.51× | 0.87× |
| grid | global | 97.824% / 99.992% | 8,278 [8,261–8,449] | 8,512 [8,491–8,686] | 9,926 [9,797–10,065] | 11,584 (500) | incremental 500 | 0.86× | 0.97× |
| grid | local | 0.194% / 0.296% | 8,227 [8,178–8,264] | 8,277 [8,146–8,405] | 154 [151–154] | 183 (500) | incremental 500 | 54.44× | 0.99× |
| grid | mixed | 0.082% / 11.342% | 7,300 [7,253–7,420] | 8,296 [8,241–8,357] | 142 [140–145] | 255 (500) | incremental 500 | 58.60× | 0.89× |
| grid | nonimproving | 0.000% / 0.000% | 8,334 [8,257–8,558] | 8,269 [8,222–8,364] | 127 [124–128] | 150 (500) | incremental 500 | 66.16× | 1.01× |
| components | decrease | 0.002% / 0.640% | 2,863 [2,844–2,948] | 927 [919–989] | 96.9 [94.0–102] | 132 (500) | incremental 500 | 9.78× | 3.03× |
| components | delete | 0.008% / 2.466% | 2,879 [2,834–2,906] | 935 [926–960] | 99.4 [98.0–108] | 151 (500) | incremental 500 | 9.42× | 3.07× |
| components | global | 3.792% / 5.480% | 3,297 [2,998–3,574] | 972 [933–996] | 521 [483–528] | 715 (500) | incremental 500 | 1.91× | 3.22× |
| components | local | 0.189% / 0.298% | 3,709 [3,685–3,863] | 898 [880–976] | 78.0 [74.8–88.2] | 124 (500) | incremental 500 | 11.60× | 4.18× |
| components | mixed | 0.064% / 0.114% | 2,892 [2,827–3,213] | 955 [920–972] | 107 [105–115] | 146 (500) | incremental 500 | 8.71× | 3.10× |
| components | nonimproving | 0.000% / 0.000% | 3,817 [3,785–3,881] | 953 [940–1,075] | 105 [101–110] | 139 (500) | incremental 500 | 9.31× | 3.93× |
| hub | decrease | 0.012% / 5.858% | 9,029 [8,949–9,088] | 10,567 [10,471–10,613] | 147 [146–150] | 187 (500) | incremental 500 | 71.52× | 0.86× |
| hub | delete | 0.012% / 1.822% | 9,048 [8,922–9,090] | 10,630 [10,306–10,962] | 153 [152–158] | 188 (500) | incremental 500 | 68.67× | 0.86× |
| hub | global | 10.109% / 52.952% | 9,158 [9,066–9,475] | 10,739 [10,637–10,818] | 2,209 [2,119–2,258] | 5,722 (500) | incremental 500 | 5.03× | 0.86× |
| hub | local | 0.064% / 0.074% | 9,368 [9,003–9,531] | 10,657 [10,312–10,749] | 174 [173–175] | 205 (500) | incremental 500 | 60.65× | 0.88× |
| hub | mixed | 0.024% / 0.032% | 8,981 [8,934–9,152] | 10,642 [10,282–10,884] | 169 [166–170] | 196 (500) | incremental 500 | 63.04× | 0.85× |
| hub | nonimproving | 0.000% / 0.000% | 10,147 [10,059–10,189] | 10,661 [10,636–10,858] | 134 [133–136] | 155 (500) | incremental 500 | 79.93× | 0.95× |
| chain | decrease | 97.282% / 99.974% | 10,017 [9,902–10,114] | 10,016 [9,858–10,112] | 10,972 [10,933–11,082] | 12,426 (500) | incremental 500 | 0.91× | 1.00× |
| chain | delete | 90.654% / 99.956% | 9,915 [9,760–10,034] | 9,955 [9,872–10,048] | 11,283 [11,242–11,319] | 12,432 (500) | incremental 15, rebuild 485 | 0.88× | 0.99× |
| chain | global | 99.674% / 99.996% | 10,329 [10,308–10,573] | 10,124 [10,110–10,196] | 12,607 [12,569–12,650] | 13,495 (500) | incremental 500 | 0.81× | 1.01× |
| chain | local | 0.032% / 0.032% | 10,752 [10,703–10,780] | 9,859 [9,819–9,980] | 43.4 [42.5–44.2] | 53.3 (500) | incremental 500 | 227.38× | 1.09× |
| chain | mixed | 38.222% / 98.948% | 10,036 [9,938–10,120] | 9,995 [9,943–10,092] | 1,900 [1,811–1,919] | 7,091 (500) | incremental 480, rebuild 20 | 5.41× | 1.00× |
| chain | nonimproving | 0.000% / 0.000% | 11,108 [11,025–11,141] | 10,165 [10,073–10,420] | 129 [129–132] | 153 (500) | incremental 500 | 78.25× | 1.09× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 6,657 [6,640–6,829] | 2,999 [2,856–3,080] | 402 [397–408] | 498 (500) | incremental 500 | 7.44× | 2.18× |
| ring | insert | n/a | 7,019 [6,805–7,144] | 3,164 [3,091–3,227] | 120 [119–125] | 159 (500) | incremental 500 | 26.22× | 2.18× |
| grid | delete | n/a | 5,142 [4,967–5,220] | 2,334 [2,283–2,374] | 133 [130–137] | 163 (500) | incremental 500 | 17.55× | 2.22× |
| grid | insert | n/a | 5,229 [5,172–5,303] | 2,482 [2,364–2,560] | 110 [101–113] | 156 (500) | incremental 500 | 22.90× | 2.13× |
| components | delete | n/a | 6,570 [6,499–6,716] | 2,838 [2,734–2,977] | 358 [351–370] | 422 (500) | incremental 500 | 8.01× | 2.21× |
| components | insert | n/a | 7,058 [6,862–7,179] | 2,985 [2,893–3,033] | 129 [122–129] | 163 (500) | incremental 500 | 23.62× | 2.35× |
| hub | delete | n/a | 6,148 [5,736–6,511] | 3,403 [3,079–3,493] | 1,765 [1,753–1,792] | 2,031 (500) | incremental 500 | 1.90× | 1.84× |
| hub | insert | n/a | 7,032 [6,927–7,264] | 3,353 [3,189–3,405] | 124 [117–131] | 151 (500) | incremental 500 | 27.00× | 2.13× |
| chain | delete | n/a | 5,934 [5,762–6,034] | 2,108 [2,076–2,156] | 143 [139–144] | 172 (500) | incremental 500 | 15.00× | 2.78× |
| chain | insert | n/a | 6,345 [6,241–6,569] | 2,587 [2,528–2,606] | 116 [112–124] | 154 (500) | incremental 500 | 22.52× | 2.42× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / chain / global: B/C = 0.81× (500 pairs)
- sssp / grid / global: B/C = 0.86× (500 pairs)
- sssp / chain / delete: B/C = 0.88× (500 pairs)
- sssp / chain / decrease: B/C = 0.91× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

Materialization: **Not matched across methods in this run** (raw data from before the harness materialized the same output for every method): method A compared every distance or component label with the base version, B and C built the index diff (shortest paths) or only read the component count (connectivity). The materialize column and the workflow totals below therefore do not measure equal work; branch→probe is unaffected.

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 4,574 | 3.50 | 0.00 | 2,090 | 0.35 | 14.0 | 1,820 |
| conn | delete | B | 1.30 | 85.4 | 4.40 | 2,874 | 21.3 | 0.00 | 92.3 |
| conn | delete | C | 1.30 | 84.0 | 4.10 | 301 | 14.0 | 0.00 | 49.0 |
| conn | insert | A | 4,720 | 19.4 | 0.00 | 2,179 | 0.40 | 13.9 | 2,034 |
| conn | insert | B | 1.40 | 96.6 | 4.60 | 3,030 | 23.6 | 0.00 | 99.5 |
| conn | insert | C | 1.40 | 93.5 | 4.40 | 8.20 | 13.6 | 0.00 | 53.5 |
| sssp | decrease | A | 2,435 | 2.20 | 0.00 | 7,018 | 0.40 | 26.8 | 1,232 |
| sssp | decrease | B | 1.50 | 102 | 4.50 | 10,581 | 21.0 | 160 | 130 |
| sssp | decrease | C | 1.50 | 102 | 4.70 | 39.6 | 10.8 | 10.8 | 81.1 |
| sssp | delete | A | 2,425 | 1.50 | 0.00 | 7,007 | 0.40 | 26.8 | 1,229 |
| sssp | delete | B | 1.50 | 102 | 4.50 | 10,554 | 20.6 | 152 | 128 |
| sssp | delete | C | 1.50 | 102 | 4.70 | 38.0 | 10.7 | 5.80 | 79.0 |
| sssp | global | A | 2,534 | 7.60 | 0.00 | 7,740 | 0.40 | 26.4 | 1,290 |
| sssp | global | B | 1.50 | 113 | 4.50 | 11,310 | 20.7 | 2,130 | 139 |
| sssp | global | C | 1.50 | 114 | 4.80 | 8,675 | 20.9 | 2,055 | 130 |
| sssp | local | A | 3,170 | 6.50 | 0.00 | 7,272 | 0.50 | 27.9 | 1,649 |
| sssp | local | B | 1.50 | 101 | 4.40 | 10,632 | 20.7 | 165 | 125 |
| sssp | local | C | 1.50 | 101 | 4.40 | 54.5 | 10.6 | 16.0 | 80.9 |
| sssp | mixed | A | 2,420 | 5.50 | 0.00 | 7,019 | 0.40 | 26.6 | 1,232 |
| sssp | mixed | B | 1.50 | 110 | 8.30 | 10,577 | 20.9 | 154 | 130 |
| sssp | mixed | C | 1.50 | 110 | 8.70 | 32.8 | 10.7 | 8.50 | 81.2 |
| sssp | nonimproving | A | 3,251 | 8.30 | 0.00 | 7,252 | 0.50 | 27.7 | 1,684 |
| sssp | nonimproving | B | 1.50 | 112 | 4.90 | 10,597 | 20.7 | 144 | 134 |
| sssp | nonimproving | C | 1.50 | 111 | 4.70 | 9.90 | 10.8 | 0.40 | 80.8 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

Not a like-for-like total: the materialization of this run's raw data differs per method (see the phase breakdown).

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 6,923.4 [6,909.2–6,951.9] | 7,025.6 [6,974.6–7,103.5] | 1,259.1 [1,248.9–1,366.3] | 5.50× | 5.58× | 44.1 | 9,514.5 | 5 scenarios |
| sssp | grid | 600 | 5,624.1 [5,557.3–5,656.5] | 5,614.7 [5,558.6–5,620.6] | 1,513.3 [1,507.5–1,533.9] | 3.72× | 3.71× | 44.4 | 6,920.6 | 7 scenarios |
| sssp | components | 600 | 2,687.8 [2,661.6–2,758.5] | 681.9 [677.7–694.6] | 195.4 [193.7–203.3] | 13.76× | 3.49× | 42.5 | 4,224.5 | 11 scenarios |
| sssp | hub | 600 | 6,502.4 [6,450.1–6,583.9] | 6,790.0 [6,736.9–6,903.0] | 515.3 [510.9–522.1] | 12.62× | 13.18× | 54.2 | 10,069.7 | 6 scenarios |
| sssp | chain | 600 | 7,148.7 [7,129.3–7,194.3] | 7,063.5 [7,048.1–7,158.9] | 4,643.2 [4,602.2–4,735.7] | 1.54× | 1.52× | 40.0 | 4,242.5 | 10 scenarios |
| conn | ring | 200 | 1,765.8 [1,718.2–1,793.6] | 693.7 [671.8–698.6] | 113.1 [108.3–114.0] | 15.61× | 6.13× | 33.1 | 8,441.4 | 4 scenarios |
| conn | grid | 200 | 1,351.5 [1,319.7–1,396.0] | 540.6 [522.4–550.6] | 67.2 [66.5–70.0] | 20.11× | 8.04× | 23.9 | 6,539.6 | 4 scenarios |
| conn | components | 200 | 1,762.5 [1,717.7–1,784.3] | 671.6 [639.3–682.9] | 107.3 [104.1–115.8] | 16.42× | 6.26× | 33.5 | 8,441.8 | 4 scenarios |
| conn | hub | 200 | 1,667.1 [1,637.4–1,784.0] | 766.6 [703.8–774.5] | 250.6 [245.6–252.5] | 6.65× | 3.06× | 35.2 | 7,265.6 | 5 scenarios |
| conn | chain | 200 | 1,622.2 [1,559.3–1,668.2] | 543.9 [532.7–547.2] | 77.3 [75.3–96.0] | 20.99× | 7.04× | 30.1 | 7,873.4 | 4 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 5,445 | 7,714 | 7.6 MiB | 45.9 MiB | n/a | n/a | 213.3 KiB |
| sssp | ring | B | 49,242 | 11,230 | 15.1 MiB | 74.2 MiB | n/a | n/a | 347.9 KiB |
| sssp | ring | C | 46,482 | 10,911 | 15.1 MiB | 74.2 MiB | n/a | n/a | 348.5 KiB |
| sssp | grid | A | 5,307 | 5,080 | 7.4 MiB | 45.1 MiB | n/a | n/a | 213.3 KiB |
| sssp | grid | B | 45,938 | 9,387 | 14.9 MiB | 72.5 MiB | n/a | n/a | 347.9 KiB |
| sssp | grid | C | 46,380 | 8,565 | 14.9 MiB | 72.5 MiB | n/a | n/a | 348.7 KiB |
| sssp | components | A | 5,574 | 747 | 7.6 MiB | 46.4 MiB | n/a | n/a | 213.3 KiB |
| sssp | components | B | 48,128 | 1,171 | 14.3 MiB | 74.3 MiB | n/a | n/a | 347.9 KiB |
| sssp | components | C | 47,652 | 1,169 | 14.3 MiB | 74.3 MiB | n/a | n/a | 348.5 KiB |
| sssp | hub | A | 4,980 | 7,361 | 7.6 MiB | 47.5 MiB | n/a | n/a | 213.3 KiB |
| sssp | hub | B | 54,210 | 10,399 | 15.1 MiB | 74.4 MiB | n/a | n/a | 347.9 KiB |
| sssp | hub | C | 55,848 | 10,870 | 15.1 MiB | 74.3 MiB | n/a | n/a | 348.5 KiB |
| sssp | chain | A | 5,478 | 7,712 | 7.4 MiB | 44.1 MiB | n/a | n/a | 213.3 KiB |
| sssp | chain | B | 42,402 | 10,197 | 14.8 MiB | 72.2 MiB | n/a | n/a | 347.9 KiB |
| sssp | chain | C | 42,952 | 10,213 | 14.8 MiB | 71.9 MiB | n/a | n/a | 356.2 KiB |
| conn | ring | A | 11,132 | 2,465 | 13.8 MiB | 65.9 MiB | n/a | n/a | 211.1 KiB |
| conn | ring | B | 42,610 | 3,301 | 13.8 MiB | 85.1 MiB | n/a | n/a | 215.7 KiB |
| conn | ring | C | 43,148 | 3,436 | 13.8 MiB | 85.1 MiB | n/a | n/a | 216.3 KiB |
| conn | grid | A | 7,509 | 1,764 | 9.2 MiB | 48.7 MiB | n/a | n/a | 211.1 KiB |
| conn | grid | B | 31,131 | 2,614 | 11.3 MiB | 62.5 MiB | n/a | n/a | 215.7 KiB |
| conn | grid | C | 30,784 | 2,572 | 11.3 MiB | 62.5 MiB | n/a | n/a | 216.3 KiB |
| conn | components | A | 11,655 | 2,350 | 13.8 MiB | 65.9 MiB | n/a | n/a | 211.1 KiB |
| conn | components | B | 42,764 | 3,248 | 13.8 MiB | 85.2 MiB | n/a | n/a | 215.7 KiB |
| conn | components | C | 44,242 | 3,260 | 13.8 MiB | 85.2 MiB | n/a | n/a | 216.3 KiB |
| conn | hub | A | 11,937 | 2,444 | 11.9 MiB | 62.4 MiB | n/a | n/a | 211.1 KiB |
| conn | hub | B | 45,119 | 3,580 | 12.8 MiB | 79.6 MiB | n/a | n/a | 215.7 KiB |
| conn | hub | C | 46,092 | 3,598 | 12.8 MiB | 79.6 MiB | n/a | n/a | 216.3 KiB |
| conn | chain | A | 10,290 | 1,779 | 13.3 MiB | 64.4 MiB | n/a | n/a | 211.1 KiB |
| conn | chain | B | 38,363 | 2,348 | 13.6 MiB | 82.3 MiB | n/a | n/a | 215.7 KiB |
| conn | chain | C | 39,791 | 2,375 | 13.6 MiB | 82.3 MiB | n/a | n/a | 216.3 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH standard-dynamic:END -->

<!-- BENCH compare-0.2:START -->
### 0.1 → 0.2: `standard-20261220-opt` → `standard-20261221` (profile `standard`)

Same generator, seeds, profile, harness flags and machine; the library changed from 0.1 after the kernel optimization to 0.2.0 with the default conservative policy. Method A does not use the library, so its ratio measures run-to-run drift. Ratios are after/before of the median branch→probe time (lower is faster); geometric mean and range over all workload × cohort cells of the stream family.

| Kind | Method | cells | geometric mean after/before | min | max |
|---|---|---|---|---|---|
| conn | A | 10 | 0.99× | 0.96× | 1.02× |
| conn | B | 10 | 1.04× | 0.88× | 1.21× |
| conn | C | 10 | 1.00× | 0.93× | 1.06× |
| sssp | A | 30 | 1.00× | 0.96× | 1.04× |
| sssp | B | 30 | 1.01× | 0.95× | 1.04× |
| sssp | C | 30 | 0.91× | 0.52× | 1.11× |

Shortest paths, median branch→probe µs before → after (stream family):

| Workload | Cohort | A | B | C | B/C paired before → after | A/B paired before → after |
|---|---|---|---|---|---|---|
| chain | decrease | 9,941 → 9,883 | 9,780 → 9,964 | 21,017 → 10,966 | 0.47× → 0.91× | 1.01× → 0.99× |
| chain | delete | 9,920 → 9,871 | 9,761 → 9,939 | 9,882 → 10,004 | 1.00× → 0.99× | 1.01× → 0.99× |
| chain | global | 10,452 → 10,355 | 10,020 → 10,253 | 23,526 → 12,632 | 0.43× → 0.81× | 1.03× → 1.01× |
| chain | local | 10,736 → 10,673 | 9,782 → 9,892 | 44.2 → 45.0 | 223.07× → 219.63× | 1.10× → 1.08× |
| chain | mixed | 10,059 → 9,927 | 9,814 → 9,968 | 6,158 → 3,305 | 1.63× → 3.03× | 1.02× → 1.00× |
| chain | nonimproving | 11,041 → 11,102 | 9,941 → 10,147 | 133 → 133 | 75.76× → 77.25× | 1.10× → 1.09× |
| components | decrease | 2,886 → 2,921 | 962 → 981 | 98.3 → 98.0 | 10.12× → 9.88× | 2.93× → 2.99× |
| components | delete | 2,950 → 2,928 | 990 → 984 | 964 → 971 | 1.01× → 1.00× | 3.00× → 2.97× |
| components | global | 3,090 → 3,129 | 990 → 968 | 484 → 500 | 2.13× → 2.01× | 3.12× → 3.24× |
| components | local | 3,756 → 3,899 | 918 → 904 | 80.0 → 79.2 | 10.93× → 11.66× | 4.08× → 4.15× |
| components | mixed | 2,930 → 2,847 | 971 → 962 | 168 → 161 | 5.23× → 5.57× | 3.09× → 2.92× |
| components | nonimproving | 3,871 → 3,888 | 968 → 988 | 109 → 102 | 8.92× → 9.76× | 3.86× → 3.83× |
| grid | decrease | 7,288 → 7,454 | 8,220 → 8,323 | 148 → 145 | 57.66× → 59.38× | 0.89× → 0.88× |
| grid | delete | 7,338 → 7,272 | 8,268 → 8,460 | 8,474 → 8,323 | 0.98× → 1.03× | 0.90× → 0.85× |
| grid | global | 8,234 → 8,411 | 8,570 → 8,580 | 13,681 → 9,850 | 0.63× → 0.90× | 0.97× → 0.94× |
| grid | local | 8,331 → 8,302 | 8,227 → 8,399 | 159 → 154 | 52.71× → 56.10× | 1.01× → 0.96× |
| grid | mixed | 7,515 → 7,238 | 8,217 → 8,447 | 219 → 208 | 35.98× → 39.98× | 0.90× → 0.84× |
| grid | nonimproving | 8,439 → 8,309 | 8,197 → 8,436 | 124 → 126 | 66.67× → 68.53× | 1.02× → 0.97× |
| hub | decrease | 9,018 → 9,146 | 10,791 → 10,532 | 151 → 148 | 72.07× → 70.67× | 0.83× → 0.86× |
| hub | delete | 9,026 → 9,071 | 11,070 → 10,564 | 10,867 → 10,628 | 1.00× → 1.00× | 0.83× → 0.85× |
| hub | global | 9,072 → 9,145 | 10,940 → 10,560 | 1,946 → 2,153 | 5.71× → 4.94× | 0.84× → 0.86× |
| hub | local | 9,581 → 9,358 | 10,887 → 10,625 | 179 → 175 | 61.72× → 60.06× | 0.85× → 0.88× |
| hub | mixed | 9,030 → 9,100 | 10,716 → 10,606 | 190 → 189 | 55.48× → 52.79× | 0.84× → 0.85× |
| hub | nonimproving | 10,117 → 10,197 | 11,207 → 10,786 | 136 → 134 | 81.80× → 78.35× | 0.91× → 0.94× |
| ring | decrease | 9,444 → 9,505 | 10,461 → 10,864 | 165 → 160 | 61.49× → 67.27× | 0.90× → 0.87× |
| ring | delete | 9,459 → 9,576 | 10,459 → 10,799 | 10,551 → 10,692 | 0.98× → 1.01× | 0.90× → 0.87× |
| ring | global | 10,457 → 10,292 | 11,252 → 11,432 | 12,221 → 8,725 | 0.87× → 1.36× | 0.92× → 0.88× |
| ring | local | 10,372 → 10,415 | 10,582 → 10,759 | 173 → 169 | 59.55× → 64.06× | 0.98× → 0.94× |
| ring | mixed | 9,553 → 9,501 | 10,458 → 10,743 | 9,952 → 10,231 | 1.18× → 1.19× | 0.91× → 0.87× |
| ring | nonimproving | 10,487 → 10,536 | 10,551 → 10,701 | 139 → 137 | 74.83× → 78.72× | 1.00× → 0.96× |

Complete repeated workflow (stream family), median total ms before → after (materialization not matched across methods in either run, so A/C is not like-for-like):

| Kind | Workload | A | B | C | A/C before → after |
|---|---|---|---|---|---|
| conn | chain | 1,635 → 1,642 | 562 → 564 | 318 → 289 | 5.14× → 5.68× |
| conn | components | 1,870 → 1,798 | 730 → 781 | 413 → 374 | 4.52× → 4.80× |
| conn | grid | 1,426 → 1,398 | 576 → 554 | 321 → 308 | 4.44× → 4.54× |
| conn | hub | 1,793 → 1,780 | 873 → 796 | 484 → 443 | 3.71× → 4.02× |
| conn | ring | 1,845 → 1,734 | 723 → 706 | 410 → 376 | 4.50× → 4.62× |
| sssp | chain | 7,156 → 7,132 | 7,045 → 7,105 | 7,019 → 4,902 | 1.02× → 1.45× |
| sssp | components | 2,731 → 2,716 | 789 → 688 | 371 → 330 | 7.36× → 8.22× |
| sssp | grid | 5,647 → 5,639 | 5,608 → 5,667 | 3,224 → 2,721 | 1.75× → 2.07× |
| sssp | hub | 6,529 → 6,559 | 7,014 → 6,856 | 2,183 → 2,077 | 2.99× → 3.16× |
| sssp | ring | 6,912 → 6,943 | 6,983 → 7,049 | 3,272 → 2,915 | 2.11× → 2.38× |

One-time costs (stream family), median before → after:

| Kind | Workload | Method | ingest ms | after/before | first index ms | base live bytes |
|---|---|---|---|---|---|---|
| conn | chain | A | 10.7 → 10.0 | 0.94× | 1.7 → 1.5 | 13.3 MiB → 13.3 MiB |
| conn | chain | B | 75.6 → 39.0 | 0.52× | 2.1 → 2.3 | 13.4 MiB → 13.6 MiB |
| conn | chain | C | 78.9 → 39.4 | 0.50× | 2.3 → 2.3 | 13.4 MiB → 13.6 MiB |
| conn | components | A | 12.1 → 11.0 | 0.91× | 2.5 → 2.4 | 13.8 MiB → 13.8 MiB |
| conn | components | B | 89.2 → 47.8 | 0.54× | 3.6 → 3.8 | 13.6 MiB → 13.8 MiB |
| conn | components | C | 86.0 → 44.9 | 0.52× | 3.2 → 3.3 | 13.6 MiB → 13.8 MiB |
| conn | grid | A | 7.5 → 7.4 | 0.99× | 1.8 → 1.8 | 9.2 MiB → 9.2 MiB |
| conn | grid | B | 57.5 → 32.3 | 0.56× | 2.6 → 2.9 | 11.1 MiB → 11.3 MiB |
| conn | grid | C | 56.0 → 31.4 | 0.56× | 2.5 → 2.8 | 11.1 MiB → 11.3 MiB |
| conn | hub | A | 12.0 → 12.0 | 0.99× | 2.4 → 2.5 | 11.9 MiB → 11.9 MiB |
| conn | hub | B | 85.9 → 46.6 | 0.54× | 4.1 → 4.2 | 12.6 MiB → 12.8 MiB |
| conn | hub | C | 95.7 → 48.4 | 0.51× | 4.8 → 3.8 | 12.6 MiB → 12.8 MiB |
| conn | ring | A | 11.4 → 11.5 | 1.01× | 2.4 → 2.5 | 13.8 MiB → 13.8 MiB |
| conn | ring | B | 85.7 → 44.6 | 0.52× | 3.5 → 3.3 | 13.6 MiB → 13.8 MiB |
| conn | ring | C | 82.1 → 44.4 | 0.54× | 3.3 → 3.2 | 13.6 MiB → 13.8 MiB |
| sssp | chain | A | 5.7 → 5.4 | 0.96× | 7.6 → 7.6 | 7.4 MiB → 7.4 MiB |
| sssp | chain | B | 82.7 → 43.6 | 0.53× | 10.6 → 10.3 | 14.8 MiB → 14.8 MiB |
| sssp | chain | C | 83.8 → 42.4 | 0.51× | 10.4 → 10.1 | 14.8 MiB → 14.8 MiB |
| sssp | components | A | 5.4 → 5.4 | 0.98× | 0.7 → 0.7 | 7.6 MiB → 7.6 MiB |
| sssp | components | B | 100.1 → 49.9 | 0.50× | 1.6 → 1.4 | 14.3 MiB → 14.3 MiB |
| sssp | components | C | 90.7 → 48.4 | 0.53× | 1.5 → 1.3 | 14.3 MiB → 14.3 MiB |
| sssp | grid | A | 5.2 → 5.2 | 1.00× | 5.0 → 5.1 | 7.4 MiB → 7.4 MiB |
| sssp | grid | B | 85.4 → 45.5 | 0.53× | 9.2 → 9.1 | 14.9 MiB → 14.9 MiB |
| sssp | grid | C | 86.7 → 44.4 | 0.51× | 8.9 → 8.7 | 14.9 MiB → 14.9 MiB |
| sssp | hub | A | 5.1 → 5.0 | 0.97× | 7.4 → 7.5 | 7.6 MiB → 7.6 MiB |
| sssp | hub | B | 105.8 → 53.9 | 0.51× | 11.7 → 10.5 | 15.1 MiB → 15.1 MiB |
| sssp | hub | C | 115.2 → 59.0 | 0.51× | 12.6 → 12.2 | 15.1 MiB → 15.1 MiB |
| sssp | ring | A | 5.5 → 5.4 | 0.98× | 7.7 → 7.4 | 7.6 MiB → 7.6 MiB |
| sssp | ring | B | 92.8 → 47.8 | 0.52× | 12.1 → 11.5 | 15.1 MiB → 15.1 MiB |
| sssp | ring | C | 93.7 → 46.9 | 0.50× | 11.5 → 11.4 | 15.1 MiB → 15.1 MiB |

<!-- BENCH compare-0.2:END -->

The 0.1 kernel optimization that the first standard run prompted, kept for reference:

<!-- BENCH compare:START -->
### Before/after the kernel optimization: `standard-20261220` → `standard-20261220-opt` (profile `standard`)

Same generator, seeds, profile, harness flags and machine; only the library changed (see [decision 16](decisions.md)). Method A does not use the library, so its ratio measures run-to-run drift. Ratios are after/before of the median branch→probe time (lower is faster); geometric mean and range over all workload × cohort cells of the stream family.

| Kind | Method | cells | geometric mean after/before | min | max |
|---|---|---|---|---|---|
| conn | A | 10 | 1.02× | 0.96× | 1.08× |
| conn | B | 10 | 1.03× | 0.96× | 1.17× |
| conn | C | 10 | 1.01× | 0.95× | 1.12× |
| sssp | A | 30 | 0.97× | 0.89× | 1.01× |
| sssp | B | 30 | 0.55× | 0.42× | 0.64× |
| sssp | C | 30 | 0.81× | 0.44× | 1.02× |

Shortest paths, median branch→probe µs before → after (stream family):

| Workload | Cohort | A | B | C | B/C paired before → after | A/B paired before → after |
|---|---|---|---|---|---|---|
| chain | decrease | 10,155 → 9,941 | 15,363 → 9,780 | 27,954 → 21,017 | 0.58× → 0.47× | 0.66× → 1.01× |
| chain | delete | 10,279 → 9,920 | 15,389 → 9,761 | 15,360 → 9,882 | 1.00× → 1.00× | 0.66× → 1.01× |
| chain | global | 10,677 → 10,452 | 16,231 → 10,020 | 30,394 → 23,526 | 0.52× → 0.43× | 0.67× → 1.03× |
| chain | local | 11,071 → 10,736 | 15,251 → 9,782 | 45.9 → 44.2 | 348.02× → 223.07× | 0.71× → 1.10× |
| chain | mixed | 10,350 → 10,059 | 15,393 → 9,814 | 7,417 → 6,158 | 2.13× → 1.63× | 0.67× → 1.02× |
| chain | nonimproving | 11,237 → 11,041 | 15,452 → 9,941 | 134 → 133 | 117.79× → 75.76× | 0.72× → 1.10× |
| components | decrease | 3,007 → 2,886 | 1,669 → 962 | 101 → 98.3 | 15.57× → 10.12× | 1.86× → 2.93× |
| components | delete | 2,984 → 2,950 | 1,615 → 990 | 1,521 → 964 | 1.01× → 1.01× | 1.92× → 3.00× |
| components | global | 3,454 → 3,090 | 1,577 → 990 | 640 → 484 | 2.52× → 2.13× | 2.13× → 3.12× |
| components | local | 3,922 → 3,756 | 1,480 → 918 | 90.6 → 80.0 | 16.25× → 10.93× | 2.60× → 4.08× |
| components | mixed | 2,891 → 2,930 | 1,592 → 971 | 182 → 168 | 8.28× → 5.23× | 1.88× → 3.09× |
| components | nonimproving | 3,997 → 3,871 | 1,580 → 968 | 107 → 109 | 14.58× → 8.92× | 2.52× → 3.86× |
| grid | decrease | 7,818 → 7,288 | 13,909 → 8,220 | 151 → 148 | 87.25× → 57.66× | 0.57× → 0.89× |
| grid | delete | 7,420 → 7,338 | 13,503 → 8,268 | 13,704 → 8,474 | 0.98× → 0.98× | 0.55× → 0.90× |
| grid | global | 8,634 → 8,234 | 14,400 → 8,570 | 20,347 → 13,681 | 0.70× → 0.63× | 0.59× → 0.97× |
| grid | local | 8,568 → 8,331 | 13,880 → 8,227 | 159 → 159 | 87.53× → 52.71× | 0.63× → 1.01× |
| grid | mixed | 7,460 → 7,515 | 13,772 → 8,217 | 245 → 219 | 56.99× → 35.98× | 0.55× → 0.90× |
| grid | nonimproving | 8,562 → 8,439 | 13,583 → 8,197 | 127 → 124 | 105.19× → 66.67× | 0.62× → 1.02× |
| hub | decrease | 9,090 → 9,018 | 24,934 → 10,791 | 153 → 151 | 163.39× → 72.07× | 0.38× → 0.83× |
| hub | delete | 9,296 → 9,026 | 25,073 → 11,070 | 24,832 → 10,867 | 1.02× → 1.00× | 0.38× → 0.83× |
| hub | global | 9,479 → 9,072 | 24,722 → 10,940 | 2,686 → 1,946 | 9.33× → 5.71× | 0.38× → 0.84× |
| hub | local | 9,585 → 9,581 | 25,694 → 10,887 | 180 → 179 | 139.59× → 61.72× | 0.38× → 0.85× |
| hub | mixed | 9,162 → 9,030 | 25,297 → 10,716 | 198 → 190 | 118.75× → 55.48× | 0.37× → 0.84× |
| hub | nonimproving | 10,284 → 10,117 | 23,907 → 11,207 | 135 → 136 | 184.27× → 81.80× | 0.42× → 0.91× |
| ring | decrease | 9,734 → 9,444 | 19,947 → 10,461 | 169 → 165 | 126.51× → 61.49× | 0.47× → 0.90× |
| ring | delete | 9,824 → 9,459 | 20,526 → 10,459 | 20,925 → 10,551 | 0.98× → 0.98× | 0.48× → 0.90× |
| ring | global | 10,771 → 10,457 | 22,534 → 11,252 | 19,979 → 12,221 | 1.17× → 0.87× | 0.47× → 0.92× |
| ring | local | 10,945 → 10,372 | 20,900 → 10,582 | 175 → 173 | 116.54× → 59.55× | 0.52× → 0.98× |
| ring | mixed | 9,722 → 9,553 | 20,470 → 10,458 | 19,684 → 9,952 | 1.13× → 1.18× | 0.48× → 0.91× |
| ring | nonimproving | 10,818 → 10,487 | 20,285 → 10,551 | 141 → 139 | 146.25× → 74.83× | 0.53× → 1.00× |

Complete repeated workflow (stream family), median total ms before → after (materialization not matched across methods in either run, so A/C is not like-for-like):

| Kind | Workload | A | B | C | A/C before → after |
|---|---|---|---|---|---|
| conn | chain | 1,685 → 1,635 | 569 → 562 | 312 → 318 | 5.40× → 5.14× |
| conn | components | 1,767 → 1,870 | 714 → 730 | 409 → 413 | 4.32× → 4.52× |
| conn | grid | 1,382 → 1,426 | 564 → 576 | 324 → 321 | 4.26× → 4.44× |
| conn | hub | 1,744 → 1,793 | 799 → 873 | 457 → 484 | 3.81× → 3.71× |
| conn | ring | 1,827 → 1,845 | 745 → 723 | 441 → 410 | 4.14× → 4.50× |
| sssp | chain | 7,459 → 7,156 | 10,494 → 7,045 | 9,527 → 7,019 | 0.78× → 1.02× |
| sssp | components | 2,857 → 2,731 | 1,157 → 789 | 478 → 371 | 5.97× → 7.36× |
| sssp | grid | 5,795 → 5,647 | 9,110 → 5,608 | 4,707 → 3,224 | 1.23× → 1.75× |
| sssp | hub | 6,741 → 6,529 | 16,115 → 7,014 | 4,538 → 2,183 | 1.49× → 2.99× |
| sssp | ring | 7,280 → 6,912 | 13,445 → 6,983 | 5,735 → 3,272 | 1.27× → 2.11× |

<!-- BENCH compare:END -->

## Target profile: a million vertices

Run `target-20261230` ([on machines of GitHub](https://github.com/yoichiozaki/chronograph/actions/runs/52683125543), commit 6258f707):
1,000,000 vertices and 10,000,000 arcs, all five workloads, shortest paths and connectivity, all three methods on identical
plans, 1 warm-up and 5 measured repetitions: 360 processes, none of which failed, and no mismatch with the oracle. Each workload
and kind was measured as a whole on a machine of its own with four virtual processors. So every ratio is one of times from the same
machine, but these machines are shared, and they are not all of one kind: compare ratios, not times.

**One thing is reduced:** a cohort has 10 branches × 100 edits instead of 1,000 branches, so a ratio is the median of 50 pairs. With
all branches the same run would take a hundred times as long, some 600 hours, for medians that say the same more exactly
([issue #7](https://github.com/yoichiozaki/chronograph/issues/7)). Verification is **sampled**: in every scenario 2,000 vertices drawn
with a seeded generator are compared with an independent oracle outside the timed blocks.

- **A local change** (it improves at most 1% of the distances) takes 0.2 to 1.4 ms instead of 55 to 730 ms for a new index of the same
  graph: 67 times faster among many components, where the source reaches few vertices, and 340 to 1,650 times elsewhere.
- **New edges and connectivity:** 0.7 to 1.5 ms instead of 87 to 510 ms, 109 to 330 times faster.
- **The more a change touches, the less there is to gain:** 6.1 times where it changes 18% of the distances (hub), 2.5 times
  at 48% (ring), and nothing at 95% and more (grid, chain).
- **Deletions** cost what a new index costs (0.91 to 1.12), because the default policy builds one. The worst case of all is among
  them: a deletion at a hub takes 10% longer than a new index.
- **Memory:** a branch that is kept takes 0.7 to 13 MiB with its index, a copy as adjacency arrays 183 MiB, or 332 MiB for the
  undirected graph. The first version takes 398 to 414 MiB instead of 238 to 243 MiB (undirected 388 instead of 465 to 481 MiB).
- **What has to be paid first:** 2.4 to 5.3 seconds to read the edges into the persistent structure instead of 0.15 to 0.2, and for the
  undirected graph 2.5 to 10 instead of 0.4 to 2.1. In the mixed workflow of the profile, deletions included, this is made up for after
  13 to 67 scenarios.

<!-- BENCH target:START -->
### Run `target-20261230` — profile `target`, method C policy `conservative`

- Platform: Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, Intel(R) Xeon(R) Platinum 8370C CPU @ 2.80GHz, 4 logical CPUs (2 of 10 parts); Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, INTEL(R) XEON(R) PLATINUM 8573C, 4 logical CPUs (2 of 10 parts); Linux-7.0.0-1021-aws-x86_64-with-glibc2.43, Intel(R) Xeon(R) 6975P-C, 4 logical CPUs (4 of 10 parts); Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, AMD EPYC 7763 64-Core Processor, 4 logical CPUs (1 of 10 parts); Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, AMD EPYC 9V45 96-Core Processor, 4 logical CPUs (1 of 10 parts); toolchain: default host toolchain from rust-toolchain.toml; generator `gen-v2/splitmix64`, seed 20261220; release profile: codegen-units=4, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Measured in 10 parts, each as a whole on a machine of its own: ratios compare times of one machine, and times of two parts can come from two machines.
- Logical edges of the generated graphs (requested 10,000,000): shortest paths (directed): ring 10,000,000, grid 10,000,000, components 10,000,000, hub 10,000,000, chain 10,000,000; connectivity (undirected): ring 10,000,000, grid 10,000,000, components 10,000,000, hub 10,000,000, chain 10,000,000.
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: a seeded sample of min(2,000, n) vertex draws per scenario (with replacement) compared with an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: ru_maxrss from wait4() of the child (macOS bytes, Linux KiB*1024).
- Reduced runs (identical for all methods): retain limit none, scenario override 10.
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries; materialize = the list of vertices whose distance or canonical component label changed against the base version, with both values; the same list for every method, compared with the oracle outside timed blocks.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 250/250 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 1650.00 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 66.55 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 342.82 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 587.70 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 574.64 over 50 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 13.4 MiB vs A 183.1 MiB (92.7% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 713.1 KiB vs A 183.1 MiB (99.6% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 4.3 MiB vs A 183.1 MiB (97.6% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 5.0 MiB vs A 183.1 MiB (97.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 5.1 MiB vs A 183.1 MiB (97.2% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.017% / 0.189% | 452,077 [396,082–640,297] | 814,691 [654,565–948,123] | 898 [844–975] | 2,626 (50) | incremental 50 | 882.24× | 0.57× |
| ring | delete | 0.006% / 0.081% | 509,382 [386,612–673,710] | 787,327 [587,006–999,447] | 625,732 [559,668–1,113,847] | 1,158,085 (50) | rebuild 50 | 1.12× | 0.63× |
| ring | global | 47.672% / 73.884% | 561,231 [487,872–777,922] | 758,492 [683,137–1,204,846] | 337,376 [266,117–524,464] | 776,893 (50) | incremental 50 | 2.50× | 0.70× |
| ring | local | 0.052% / 0.074% | 455,538 [395,655–763,526] | 706,778 [593,895–944,496] | 1,233 [1,205–1,331] | 1,604 (50) | incremental 50 | 574.64× | 0.70× |
| ring | mixed | 0.017% / 0.030% | 563,571 [392,246–660,671] | 738,979 [570,945–1,070,955] | 618,545 [535,243–905,595] | 1,114,463 (50) | incremental 20, rebuild 30 | 1.28× | 0.71× |
| ring | nonimproving | 0.000% / 0.000% | 444,064 [415,012–827,062] | 744,702 [572,679–968,517] | 630 [572–644] | 768 (50) | incremental 50 | 1237.02× | 0.71× |
| grid | decrease | 0.075% / 5.805% | 325,722 [325,128–328,586] | 456,897 [455,346–460,943] | 1,116 [1,086–1,126] | 30,719 (50) | incremental 50 | 415.17× | 0.71× |
| grid | delete | 0.017% / 0.136% | 325,466 [324,213–330,237] | 457,506 [455,268–462,324] | 457,931 [454,537–459,665] | 461,288 (50) | rebuild 50 | 1.00× | 0.71× |
| grid | global | 95.456% / 97.542% | 359,962 [356,292–365,838] | 500,891 [497,688–510,423] | 482,958 [481,149–487,441] | 610,425 (50) | incremental 50 | 1.02× | 0.72× |
| grid | local | 0.068% / 0.087% | 325,676 [318,818–327,593] | 458,640 [453,856–463,782] | 1,358 [1,309–1,400] | 1,498 (50) | incremental 50 | 342.82× | 0.71× |
| grid | mixed | 0.028% / 0.049% | 323,996 [322,948–328,411] | 457,963 [455,815–461,248] | 228,327 [227,599–229,246] | 460,968 (50) | incremental 25, rebuild 25 | 199.30× | 0.71× |
| grid | nonimproving | 0.000% / 0.000% | 326,137 [318,022–329,267] | 458,184 [450,675–462,741] | 703 [684–743] | 814 (50) | incremental 50 | 646.80× | 0.71× |
| components | decrease | 0.000% / 0.004% | 65,938 [65,067–68,142] | 56,067 [55,318–57,595] | 594 [590–601] | 639 (50) | incremental 50 | 93.32× | 1.18× |
| components | delete | 0.000% / 0.006% | 66,355 [64,562–68,414] | 55,225 [55,083–57,170] | 54,990 [54,282–55,893] | 56,913 (50) | rebuild 50 | 1.01× | 1.20× |
| components | global | 5.592% / 7.621% | 66,236 [64,706–68,454] | 55,756 [55,163–56,208] | 32,827 [32,648–33,017] | 45,450 (50) | incremental 50 | 1.76× | 1.20× |
| components | local | 0.039% / 0.055% | 65,934 [65,085–69,436] | 55,067 [55,023–56,522] | 846 [835–854] | 1,005 (50) | incremental 50 | 66.55× | 1.20× |
| components | mixed | 0.015% / 0.034% | 65,585 [64,721–68,500] | 55,615 [55,273–56,494] | 54,614 [53,409–54,986] | 56,848 (50) | incremental 20, rebuild 30 | 1.04× | 1.19× |
| components | nonimproving | 0.000% / 0.000% | 66,614 [64,517–68,487] | 55,182 [54,742–57,315] | 566 [562–583] | 697 (50) | incremental 50 | 98.21× | 1.19× |
| hub | decrease | 0.001% / 0.096% | 626,804 [586,404–696,916] | 700,706 [672,406–786,274] | 879 [856–931] | 2,706 (50) | incremental 50 | 785.50× | 0.85× |
| hub | delete | 0.001% / 0.212% | 641,340 [591,668–710,250] | 731,340 [669,752–770,455] | 780,001 [722,590–875,986] | 883,278 (50) | rebuild 50 | 0.91× | 0.88× |
| hub | global | 18.094% / 40.735% | 626,440 [599,232–676,211] | 723,644 [704,931–851,697] | 130,190 [127,305–133,098] | 257,886 (50) | incremental 50 | 6.14× | 0.85× |
| hub | local | 0.011% / 0.011% | 622,068 [586,895–634,666] | 729,872 [703,438–786,377] | 1,240 [1,228–1,271] | 1,325 (50) | incremental 50 | 587.70× | 0.83× |
| hub | mixed | 0.004% / 0.005% | 632,083 [607,078–665,988] | 713,919 [666,729–726,392] | 781,121 [699,307–876,868] | 897,508 (50) | incremental 20, rebuild 30 | 0.95× | 0.89× |
| hub | nonimproving | 0.000% / 0.000% | 632,201 [613,568–637,506] | 710,661 [683,580–774,444] | 775 [768–821] | 898 (50) | incremental 50 | 940.92× | 0.86× |
| chain | decrease | 99.392% / 99.925% | 328,972 [322,701–329,754] | 350,703 [350,207–351,527] | 357,955 [357,299–360,218] | 366,132 (50) | incremental 50 | 0.98× | 0.94× |
| chain | delete | 91.048% / 99.298% | 329,040 [322,435–329,584] | 350,834 [350,403–353,238] | 350,323 [350,101–351,682] | 353,571 (50) | rebuild 50 | 1.00× | 0.94× |
| chain | global | 99.244% / 99.928% | 333,523 [333,084–335,715] | 355,146 [354,507–355,988] | 351,255 [350,813–352,493] | 354,974 (50) | incremental 50 | 1.01× | 0.94× |
| chain | local | 0.010% / 0.010% | 322,252 [320,311–322,739] | 349,500 [348,389–367,322] | 210 [194–226] | 249 (50) | incremental 50 | 1650.00× | 0.92× |
| chain | mixed | 68.796% / 92.374% | 328,822 [323,948–330,742] | 352,152 [350,437–353,782] | 205,670 [205,441–206,608] | 354,260 (50) | incremental 25, rebuild 25 | 3.37× | 0.93× |
| chain | nonimproving | 0.000% / 0.000% | 327,395 [327,346–327,757] | 355,976 [353,664–356,687] | 659 [613–708] | 787 (50) | incremental 50 | 548.77× | 0.92× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 261,997 [258,864–262,631] | 248,859 [247,287–253,102] | 248,908 [248,180–251,599] | 257,583 (50) | rebuild 50 | 1.00× | 1.05× |
| ring | insert | n/a | 278,062 [274,749–279,399] | 267,950 [265,855–269,236] | 875 [869–882] | 944 (50) | incremental 50 | 306.33× | 1.04× |
| grid | delete | n/a | 156,770 [155,217–157,515] | 121,617 [121,090–123,755] | 121,951 [120,703–122,743] | 124,040 (50) | rebuild 50 | 1.00× | 1.28× |
| grid | insert | n/a | 174,396 [173,687–177,185] | 153,270 [145,734–156,814] | 719 [695–759] | 825 (50) | incremental 50 | 204.90× | 1.17× |
| components | delete | n/a | 245,240 [240,774–246,739] | 222,761 [220,137–225,067] | 220,944 [217,909–223,781] | 226,198 (50) | rebuild 50 | 1.01× | 1.10× |
| components | insert | n/a | 271,281 [268,421–274,726] | 239,996 [237,530–242,043] | 866 [849–870] | 904 (50) | incremental 50 | 275.67× | 1.14× |
| hub | delete | n/a | 529,344 [523,323–539,999] | 510,625 [495,283–523,897] | 503,117 [483,001–507,712] | 529,911 (50) | rebuild 50 | 1.02× | 1.04× |
| hub | insert | n/a | 540,693 [527,900–549,694] | 508,326 [492,489–513,775] | 1,498 [1,487–1,548] | 1,614 (50) | incremental 50 | 330.42× | 1.07× |
| chain | delete | n/a | 123,294 [120,809–123,734] | 69,223 [68,544–69,485] | 68,918 [68,700–69,271] | 69,763 (50) | rebuild 50 | 1.00× | 1.78× |
| chain | insert | n/a | 137,429 [135,746–137,791] | 87,341 [86,845–88,040] | 796 [794–810] | 879 (50) | incremental 50 | 109.39× | 1.57× |

#### Edits per scenario

Every scenario has the declared 100 edits.

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / hub / delete: B/C = 0.91× (50 pairs)
- sssp / hub / mixed: B/C = 0.95× (50 pairs)
- sssp / chain / decrease: B/C = 0.98× (50 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 92,416 | 43.7 | 0.00 | 169,291 | 1.19 | 846 | 44,116 |
| conn | delete | B | 1.01 | 780 | 9.93 | 248,748 | 87.1 | 47,383 | 2,115 |
| conn | delete | C | 0.99 | 772 | 10.0 | 248,618 | 86.1 | 47,489 | 1,586 |
| conn | insert | A | 92,946 | 118 | 0.00 | 183,822 | 1.11 | 833 | 44,543 |
| conn | insert | B | 1.04 | 782 | 10.7 | 266,540 | 84.1 | 47,635 | 1,658 |
| conn | insert | C | 0.84 | 751 | 10.6 | 42.3 | 63.7 | 47,892 | 348 |
| sssp | decrease | A | 23,341 | 16.0 | 0.00 | 428,978 | 1.40 | 398 | 13,137 |
| sssp | decrease | B | 0.95 | 592 | 9.29 | 807,379 | 64.0 | 2,211 | 935 |
| sssp | decrease | C | 0.87 | 561 | 8.99 | 256 | 38.5 | 58.8 | 211 |
| sssp | delete | A | 23,201 | 11.4 | 0.00 | 461,844 | 1.41 | 396 | 13,270 |
| sssp | delete | B | 0.87 | 576 | 9.06 | 793,940 | 63.9 | 2,126 | 932 |
| sssp | delete | C | 0.85 | 545 | 8.73 | 625,068 | 61.5 | 2,056 | 898 |
| sssp | global | A | 23,424 | 58.2 | 0.00 | 575,038 | 1.22 | 1,934 | 13,522 |
| sssp | global | B | 1.00 | 610 | 11.3 | 945,578 | 63.5 | 25,950 | 994 |
| sssp | global | C | 1.00 | 609 | 11.1 | 367,439 | 62.7 | 24,766 | 902 |
| sssp | local | A | 23,056 | 37.7 | 0.00 | 432,489 | 1.42 | 398 | 13,007 |
| sssp | local | B | 0.94 | 537 | 9.05 | 728,711 | 62.8 | 2,336 | 913 |
| sssp | local | C | 0.84 | 519 | 8.64 | 695 | 39.4 | 203 | 272 |
| sssp | mixed | A | 23,377 | 35.1 | 0.00 | 503,914 | 1.40 | 401 | 13,505 |
| sssp | mixed | B | 0.91 | 551 | 21.1 | 698,605 | 61.1 | 2,139 | 924 |
| sssp | mixed | C | 0.87 | 537 | 21.1 | 549,831 | 59.1 | 2,044 | 887 |
| sssp | nonimproving | A | 23,102 | 59.8 | 0.00 | 451,124 | 1.33 | 374 | 12,920 |
| sssp | nonimproving | B | 0.90 | 548 | 10.7 | 735,380 | 63.4 | 2,015 | 910 |
| sssp | nonimproving | C | 0.86 | 534 | 10.4 | 34.8 | 38.3 | 1.18 | 160 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 60 | 31,816.4 [26,690.1–45,450.9] | 52,125.1 [42,708.7–65,895.2] | 18,536.3 [15,886.3–29,608.5] | 1.72× | 2.81× | 3,774.9 | 283,845.0 | 14 scenarios |
| sssp | grid | 60 | 22,122.4 [21,858.9–22,356.6] | 32,159.0 [31,882.3–32,574.1] | 16,007.6 [15,817.8–16,128.5] | 1.38× | 2.01× | 2,792.6 | 148,447.0 | 19 scenarios |
| sssp | components | 60 | 5,357.0 [5,285.1–5,486.7] | 7,984.2 [7,958.7–8,383.2] | 5,771.9 [5,724.3–5,905.2] | 0.93× | 1.38× | 4,250.3 | 63,921.9 | 67 scenarios |
| sssp | hub | 60 | 39,696.2 [38,612.5–42,410.7] | 49,299.1 [48,049.9–52,838.6] | 20,500.8 [18,280.9–22,131.8] | 1.94× | 2.40× | 5,263.1 | 408,152.0 | 13 scenarios |
| sssp | chain | 60 | 22,261.2 [21,926.5–22,418.5] | 25,839.3 [25,733.2–26,077.8] | 17,053.6 [16,986.8–17,229.2] | 1.31× | 1.52× | 2,253.1 | 124,344.2 | 19 scenarios |
| conn | ring | 20 | 7,469.9 [7,373.5–7,492.0] | 11,370.3 [11,304.7–11,489.2] | 8,637.7 [8,590.9–8,761.1] | 0.86× | 1.32× | 4,094.9 | 146,964.9 | 28 scenarios |
| conn | grid | 20 | 4,503.2 [4,501.9–4,565.0] | 6,222.9 [6,072.3–6,297.4] | 4,693.7 [4,597.1–4,848.7] | 0.96× | 1.33× | 2,172.1 | 99,144.4 | 22 scenarios |
| conn | components | 20 | 7,273.7 [7,160.4–7,322.0] | 10,231.3 [10,105.1–10,389.8] | 7,748.0 [7,699.1–7,946.3] | 0.94× | 1.32× | 3,538.7 | 149,196.4 | 24 scenarios |
| conn | hub | 20 | 15,671.6 [15,612.9–15,865.6] | 23,188.7 [22,711.2–23,379.8] | 17,903.9 [17,758.3–18,447.9] | 0.88× | 1.30× | 8,165.0 | 295,125.7 | 28 scenarios |
| conn | chain | 20 | 4,209.3 [4,143.7–4,215.9] | 5,559.4 [5,461.6–5,627.7] | 4,646.4 [4,581.8–4,675.6] | 0.91× | 1.20× | 2,495.9 | 102,714.4 | 25 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| conn | chain | B | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | chain | C | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | components | B | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | components | C | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | grid | B | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | grid | C | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | hub | B | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | hub | C | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | ring | B | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| conn | ring | C | 30 | 99.8% / 99.8% | 100.0% / 100.0% | n/a |
| sssp | chain | B | 90 | 99.9% / 99.8% | 100.0% / 100.0% | 0.0% / 0.0% |
| sssp | chain | C | 90 | 99.9% / 99.8% | 100.0% / 100.0% | 1.1% / 0.0% |
| sssp | components | B | 90 | 99.8% / 99.8% | 100.0% / 100.0% | 0.0% / 0.0% |
| sssp | components | C | 90 | 99.8% / 99.8% | 100.0% / 100.0% | 46.6% / 0.0% |
| sssp | grid | B | 90 | 99.9% / 99.8% | 100.0% / 100.0% | 0.0% / 0.0% |
| sssp | grid | C | 90 | 99.9% / 99.8% | 100.0% / 100.0% | 99.1% / 0.0% |
| sssp | hub | B | 90 | 99.8% / 99.8% | 100.0% / 100.0% | 0.0% / 0.0% |
| sssp | hub | C | 90 | 99.8% / 99.8% | 100.0% / 100.0% | 99.7% / 0.0% |
| sssp | ring | B | 90 | 99.8% / 99.8% | 100.0% / 100.0% | 0.0% / 0.0% |
| sssp | ring | C | 90 | 99.8% / 99.8% | 100.0% / 100.0% | 98.8% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 149,553 | 549,478 | 239.2 MiB | 1.2 GiB | 2.9 GiB | 183.1 MiB (10) | 224 B |
| sssp | ring | B | 4,848,948 | 762,198 | 412.4 MiB | 2.7 GiB | 2.7 GiB | 16.2 MiB (10) | 224 B |
| sssp | ring | C | 3,505,608 | 968,274 | 412.4 MiB | 2.7 GiB | 2.7 GiB | 5.1 MiB (10) | 224 B |
| sssp | grid | A | 173,121 | 315,841 | 243.3 MiB | 1.2 GiB | 2.9 GiB | 183.1 MiB (10) | 224 B |
| sssp | grid | B | 2,796,421 | 464,938 | 412.4 MiB | 2.7 GiB | 2.7 GiB | 16.2 MiB (10) | 224 B |
| sssp | grid | C | 2,818,756 | 463,299 | 412.4 MiB | 2.7 GiB | 2.7 GiB | 4.3 MiB (10) | 224 B |
| sssp | components | A | 200,204 | 44,990 | 239.3 MiB | 1.1 GiB | 2.8 GiB | 183.1 MiB (10) | 224 B |
| sssp | components | B | 4,519,429 | 64,487 | 398.0 MiB | 2.7 GiB | 2.7 GiB | 1.8 MiB (10) | 224 B |
| sssp | components | C | 4,431,793 | 64,395 | 398.0 MiB | 2.7 GiB | 2.7 GiB | 713.1 KiB (10) | 224 B |
| sssp | hub | A | 154,781 | 602,957 | 237.9 MiB | 1.1 GiB | 2.9 GiB | 183.1 MiB (10) | 224 B |
| sssp | hub | B | 5,133,446 | 728,222 | 413.7 MiB | 2.7 GiB | 2.7 GiB | 16.2 MiB (10) | 224 B |
| sssp | hub | C | 5,294,792 | 729,769 | 413.7 MiB | 2.7 GiB | 2.7 GiB | 5.0 MiB (10) | 224 B |
| sssp | chain | A | 168,026 | 286,428 | 240.5 MiB | 1.2 GiB | 2.9 GiB | 183.1 MiB (10) | 224 B |
| sssp | chain | B | 2,357,261 | 357,932 | 412.4 MiB | 2.7 GiB | 2.7 GiB | 16.1 MiB (10) | 224 B |
| sssp | chain | C | 2,351,229 | 357,355 | 412.4 MiB | 2.7 GiB | 2.7 GiB | 13.4 MiB (10) | 224 B |
| conn | ring | A | 851,061 | 181,073 | 465.6 MiB | 1.8 GiB | 4.9 GiB | 331.9 MiB (10) | 224 B |
| conn | ring | B | 4,970,404 | 253,729 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 8.6 MiB (10) | 224 B |
| conn | ring | C | 4,874,019 | 252,784 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 4.4 MiB (10) | 224 B |
| conn | grid | A | 383,432 | 100,805 | 481.3 MiB | 1.9 GiB | 4.9 GiB | 331.9 MiB (10) | 224 B |
| conn | grid | B | 2,539,745 | 124,774 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 8.6 MiB (10) | 224 B |
| conn | grid | C | 2,531,920 | 123,944 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 4.4 MiB (10) | 224 B |
| conn | components | A | 848,488 | 161,985 | 465.6 MiB | 1.8 GiB | 4.9 GiB | 331.9 MiB (10) | 224 B |
| conn | components | B | 4,377,678 | 222,259 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 8.6 MiB (10) | 224 B |
| conn | components | C | 4,326,986 | 221,612 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 4.4 MiB (10) | 224 B |
| conn | hub | A | 2,102,892 | 344,360 | 464.7 MiB | 1.8 GiB | 4.9 GiB | 331.9 MiB (10) | 224 B |
| conn | hub | B | 10,113,688 | 511,766 | 388.3 MiB | 3.1 GiB | 3.1 GiB | 8.6 MiB (10) | 224 B |
| conn | hub | C | 10,090,063 | 523,201 | 388.3 MiB | 3.1 GiB | 3.1 GiB | 4.4 MiB (10) | 224 B |
| conn | chain | A | 406,600 | 61,768 | 472.7 MiB | 1.8 GiB | 4.9 GiB | 331.9 MiB (10) | 224 B |
| conn | chain | B | 2,903,143 | 72,587 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 8.5 MiB (10) | 224 B |
| conn | chain | C | 2,890,398 | 72,665 | 387.6 MiB | 3.1 GiB | 3.1 GiB | 4.4 MiB (10) | 224 B |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

Retained bytes per sibling are what dropping only the retained siblings frees while the harness's per-scenario records stay allocated; bytes left after drop exclude those records (measured as the size of a copy).

<!-- BENCH target:END -->

<!-- BENCH compare-target-0.2:START -->
### 0.1 → 0.2 at 1M vertices: `target-20261220` → `target-20261221` (profile `target`)

Same reduced target configuration, generator, seeds, harness flags and machine; the library changed from 0.1 to 0.2.0 with the default conservative policy. Method A does not use the library, so its ratio measures run-to-run drift. Ratios are after/before of the median branch→probe time (lower is faster); geometric mean and range over all workload × cohort cells of the stream family.

| Kind | Method | cells | geometric mean after/before | min | max |
|---|---|---|---|---|---|
| sssp | A | 6 | 1.02× | 1.00× | 1.04× |
| sssp | B | 6 | 1.03× | 1.02× | 1.04× |
| sssp | C | 6 | 0.98× | 0.77× | 1.05× |

Shortest paths, median branch→probe µs before → after (stream family):

| Workload | Cohort | A | B | C | B/C paired before → after | A/B paired before → after |
|---|---|---|---|---|---|---|
| ring | decrease | 497,695 → 516,390 | 614,644 → 629,321 | 873 → 889 | 704.73× → 729.10× | 0.82× → 0.81× |
| ring | delete | 506,194 → 513,699 | 602,355 → 623,090 | 595,881 → 628,566 | 1.00× → 0.98× | 0.85× → 0.81× |
| ring | global | 603,192 → 616,105 | 727,111 → 753,817 | 530,264 → 410,363 | 1.47× → 2.03× | 0.83× → 0.80× |
| ring | local | 513,830 → 514,745 | 605,363 → 631,582 | 1,175 → 1,210 | 522.54× → 540.14× | 0.82× → 0.80× |
| ring | mixed | 496,438 → 506,530 | 609,926 → 628,399 | 584,268 → 602,424 | 1.08× → 1.12× | 0.81× → 0.81× |
| ring | nonimproving | 534,242 → 537,150 | 610,564 → 624,994 | 744 → 725 | 838.83× → 878.71× | 0.84× → 0.83× |

Complete repeated workflow (stream family), median total ms before → after (materialization not matched across methods in either run, so A/C is not like-for-like):

| Kind | Workload | A | B | C | A/C before → after |
|---|---|---|---|---|---|
| sssp | ring | 34,345 → 34,826 | 45,196 → 43,064 | 21,521 → 17,968 | 1.60× → 1.94× |

One-time costs (stream family), median before → after:

| Kind | Workload | Method | ingest ms | after/before | first index ms | base live bytes |
|---|---|---|---|---|---|---|
| sssp | ring | A | 171.7 → 172.5 | 1.00× | 452.2 → 464.9 | 239.2 MiB → 239.2 MiB |
| sssp | ring | B | 5,991.5 → 2,775.5 | 0.46× | 696.0 → 625.9 | 410.2 MiB → 410.2 MiB |
| sssp | ring | C | 6,007.6 → 3,012.2 | 0.50× | 623.2 → 704.1 | 410.2 MiB → 410.2 MiB |

<!-- BENCH compare-target-0.2:END -->

## Python end to end, with NetworkX

`scripts/bench_python.py` replays plans exported by the harness (`chronograph-bench export`, ring
workload, `local` and `delete` cohorts) through the **installed wheel** (methods B and C) and through
`networkx` 3.7 (method D: `graph.copy()`, the edits, `single_source_dijkstra_path_length`). One
method per process, 1 warm-up + 5 measured processes, rotated order. Every process compares its
first 10 scenarios per cohort with a NetworkX recomputation on all vertices outside the timed
blocks (0 mismatches). Each scenario's index, snapshot and writer (B, C) or graph copy and
distance dictionary (D) are destroyed in its timed drop phase; only the verified scenarios copy
their distances first, outside timing. The three runs quoted below predate this: every process
kept the result of every scenario it timed (up to 200 indexes with their snapshots for B and C,
up to 20 distance dictionaries for NetworkX) until it ended, so its heap grew with the scenario
count; their reports say so. NetworkX returns distances only, while B and C also keep predecessors
for path witnesses. On the standard profile NetworkX runs only the first 10 scenarios per cohort; the
matched comparison uses exactly those scenarios for all three methods, paired by repetition and
scenario (each run's report prints it). The report refuses any comparison unless every expected
process (warm-ups included) exists and succeeded, measured the run's plan with the declared
scenario limits, the same versions and possible times, and verified its first scenarios without a
mismatch, and no stale process files are present; the three runs quoted below pass these checks.

| Profile | Cohort | B (fresh index) | C (incremental) | D (NetworkX) | D/B | D/C |
|---|---|---|---|---|---|---|
| smoke (all 10 per cohort) | local | 128 µs | 18.4 µs | 4.21 ms | 33× | 229× |
| smoke (all 10 per cohort) | delete | 127 µs | 124 µs | 4.22 ms | 33× | 34× |
| standard (first 10 per cohort) | local | 10.3 ms | 0.15 ms | 443 ms | 43× | 2,893× |
| standard (first 10 per cohort) | delete | 10.3 ms | 11.0 ms | 461 ms | 45× | 42× |

Medians of branch→probe per scenario (branch, edits, commit, index, 64 probes) over the measured
processes, runs `python-smoke-20261221` and `python-standard-20261221` (0.2.0, default policy). With
`policy="dynamic"` (run `python-standard-20261221-dynamic`, methods B and C on the same plan) the
`delete` cohort advances incrementally in all 500 scenarios: 0.14 ms per branch→probe against
10.4 ms with a fresh index. These are measurements of this workload on this machine, not a general
ranking of the two libraries: NetworkX is a general-purpose pure-Python library and copies the whole
graph per scenario here because it has no cheap branching.

### Python end-to-end — `python-standard-20261221` (standard, workload ring, method C policy `conservative`)

- 3.13.17 on Windows-11-10.0.26300-SP0; 1 warm-up + 5 measured processes per method; scenario limits {'B': None, 'C': None, 'D': 10}; each process verified its first 10 scenarios per cohort against NetworkX on all vertices (outside timing).
- Result lifetime: **retained** (raw data from before results were released per scenario): every process kept the result of every scenario it timed (B, C: the index with its snapshot; D: the distance dictionary) until it ended, so its heap grew with every scenario and drop times exclude the results' destruction.

| Method | ingest ms | first index ms |
|---|---|---|
| B | 97.7 | 10.7 |
| C | 98.2 | 11.1 |
| D | 264.3 | 138.6 |

| Cohort | Method | scenarios | branch→probe median µs | p95 µs | index median µs | modes |
|---|---|---|---|---|---|---|
| delete | B | 500 | 10,477.0 | 11,850.5 | 10,318.4 | build 500 |
| delete | C | 500 | 10,774.8 | 12,721.0 | 10,618.6 | rebuild 500 |
| delete | D | 50 | 460,677.5 | 485,093.5 | 148,239.9 | n/a 50 |
| local | B | 500 | 10,478.8 | 11,548.9 | 10,317.4 | build 500 |
| local | C | 500 | 144.8 | 220.3 | 36.6 | incremental 500 |
| local | D | 50 | 443,141.8 | 471,796.0 | 146,725.4 | n/a 50 |

Matched comparison: median branch→probe µs over the scenarios that all three methods ran (the first k of each cohort in every measured process).

| Cohort | k | B | C | D (NetworkX) | D/B | D/C |
|---|---|---|---|---|---|---|
| delete | 10 | 10,277.5 | 10,979.3 | 460,677.5 | 45× | 42× |
| local | 10 | 10,348.0 | 153.2 | 443,141.8 | 43× | 2,893× |

### Python end-to-end — `python-standard-20261221-dynamic` (standard, workload ring, method C policy `dynamic`)

- 3.13.17 on Windows-11-10.0.26300-SP0; 1 warm-up + 5 measured processes per method; scenario limits {'B': None, 'C': None}; each process verified its first 10 scenarios per cohort against NetworkX on all vertices (outside timing).
- Result lifetime: **retained** (raw data from before results were released per scenario): every process kept the result of every scenario it timed (B, C: the index with its snapshot; D: the distance dictionary) until it ended, so its heap grew with every scenario and drop times exclude the results' destruction.

| Method | ingest ms | first index ms |
|---|---|---|
| B | 98.5 | 10.7 |
| C | 98.8 | 10.9 |

| Cohort | Method | scenarios | branch→probe median µs | p95 µs | index median µs | modes |
|---|---|---|---|---|---|---|
| delete | B | 500 | 10,398.6 | 11,266.8 | 10,245.2 | build 500 |
| delete | C | 500 | 139.3 | 289.1 | 25.5 | incremental 500 |
| local | B | 500 | 10,425.9 | 12,041.6 | 10,276.6 | build 500 |
| local | C | 500 | 149.5 | 218.1 | 36.2 | incremental 500 |

### Python end-to-end — `python-smoke-20261221` (smoke, workload ring, method C policy `conservative`)

- 3.13.17 on Windows-11-10.0.26300-SP0; 1 warm-up + 5 measured processes per method; scenario limits {'B': None, 'C': None, 'D': None}; each process verified its first 10 scenarios per cohort against NetworkX on all vertices (outside timing).
- Result lifetime: **retained** (raw data from before results were released per scenario): every process kept the result of every scenario it timed (B, C: the index with its snapshot; D: the distance dictionary) until it ended, so its heap grew with every scenario and drop times exclude the results' destruction.

| Method | ingest ms | first index ms |
|---|---|---|
| B | 1.7 | 0.1 |
| C | 1.6 | 0.1 |
| D | 3.2 | 1.8 |

| Cohort | Method | scenarios | branch→probe median µs | p95 µs | index median µs | modes |
|---|---|---|---|---|---|---|
| delete | B | 50 | 126.8 | 193.5 | 107.2 | build 50 |
| delete | C | 50 | 123.8 | 152.8 | 108.0 | rebuild 50 |
| delete | D | 50 | 4,216.2 | 5,824.3 | 1,386.1 | n/a 50 |
| local | B | 50 | 127.5 | 202.6 | 107.1 | build 50 |
| local | C | 50 | 18.4 | 28.8 | 2.4 | incremental 50 |
| local | D | 50 | 4,207.4 | 4,610.2 | 1,395.0 | n/a 50 |

Matched comparison: median branch→probe µs over the scenarios that all three methods ran (the first k of each cohort in every measured process).

| Cohort | k | B | C | D (NetworkX) | D/B | D/C |
|---|---|---|---|---|---|---|
| delete | 10 | 126.8 | 123.8 | 4,216.2 | 33× | 34× |
| local | 10 | 127.5 | 18.4 | 4,207.4 | 33× | 229× |

<!-- BENCH smoke:START -->
### Run `smoke-20261221` — profile `smoke`, method C policy `conservative`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 250/250 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 12.41 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 11.20 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 2.18 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 7.81 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 28.05 over 50 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 22.7 KiB vs A 109.2 KiB (79.3% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 13.7 KiB vs A 110.6 KiB (87.6% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 19.4 KiB vs A 111.4 KiB (82.6% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 23.4 KiB vs A 112.7 KiB (79.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 20.1 KiB vs A 111.0 KiB (81.9% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.350% / 89.800% | 123 [121–128] | 116 [113–116] | 7.85 [7.45–7.90] | 134 (50) | incremental 50 | 15.15× | 1.08× |
| ring | delete | 0.800% / 2.400% | 124 [121–128] | 114 [112–116] | 116 [111–117] | 132 (50) | rebuild 50 | 0.98× | 1.08× |
| ring | global | 94.550% / 96.100% | 126 [123–132] | 118 [116–122] | 160 [152–164] | 180 (50) | incremental 50 | 0.76× | 1.07× |
| ring | local | 0.600% / 0.700% | 122 [119–126] | 116 [114–118] | 9.05 [8.90–10.4] | 12.6 (50) | incremental 50 | 12.41× | 1.07× |
| ring | mixed | 0.150% / 6.300% | 122 [120–126] | 117 [115–119] | 115 [114–118] | 126 (50) | incremental 15, rebuild 35 | 1.01× | 1.05× |
| ring | nonimproving | 0.000% / 0.000% | 124 [123–130] | 119 [115–122] | 9.40 [8.85–9.60] | 36.8 (50) | incremental 50 | 13.19× | 1.06× |
| grid | decrease | 0.200% / 36.300% | 109 [105–112] | 97.3 [94.0–98.0] | 7.20 [6.95–13.8] | 49.7 (50) | incremental 50 | 12.98× | 1.12× |
| grid | delete | 1.500% / 62.700% | 109 [106–111] | 98.4 [97.0–99.7] | 103 [101–149] | 159 (50) | rebuild 50 | 0.95× | 1.09× |
| grid | global | 98.400% / 99.300% | 115 [112–121] | 102 [99.2–102] | 170 [169–172] | 186 (50) | incremental 50 | 0.60× | 1.12× |
| grid | local | 0.650% / 0.900% | 118 [110–120] | 100 [97.4–149] | 8.85 [8.75–9.35] | 12.1 (50) | incremental 50 | 11.20× | 1.11× |
| grid | mixed | 0.200% / 13.500% | 112 [110–113] | 100 [97.8–101] | 104 [101–106] | 150 (50) | incremental 20, rebuild 30 | 1.00× | 1.12× |
| grid | nonimproving | 0.000% / 0.000% | 127 [124–128] | 102 [101–105] | 8.70 [8.50–17.8] | 30.2 (50) | incremental 50 | 11.90× | 1.22× |
| components | decrease | 0.000% / 0.400% | 46.9 [43.6–54.3] | 13.2 [12.8–16.9] | 7.10 [7.00–7.30] | 8.30 (50) | incremental 50 | 1.95× | 3.35× |
| components | delete | 0.250% / 1.700% | 46.5 [44.5–51.9] | 15.5 [14.8–16.1] | 17.2 [16.4–17.9] | 29.4 (50) | rebuild 50 | 0.90× | 3.03× |
| components | global | 4.500% / 4.500% | 49.8 [46.1–57.0] | 14.6 [13.8–18.1] | 12.7 [12.2–13.3] | 16.9 (50) | incremental 50 | 1.14× | 3.28× |
| components | local | 0.700% / 0.800% | 53.9 [47.2–55.3] | 16.1 [15.8–16.4] | 7.40 [7.20–8.00] | 10.1 (50) | incremental 50 | 2.18× | 3.15× |
| components | mixed | 0.200% / 0.200% | 47.5 [44.1–51.1] | 17.2 [16.2–19.6] | 9.50 [8.85–10.1] | 20.9 (50) | incremental 35, rebuild 15 | 1.84× | 2.70× |
| components | nonimproving | 0.000% / 0.000% | 50.5 [45.0–58.5] | 15.8 [15.1–16.5] | 7.80 [7.65–8.20] | 32.0 (50) | incremental 50 | 1.88× | 3.12× |
| hub | decrease | 0.100% / 0.300% | 93.2 [89.8–97.0] | 80.9 [78.9–82.0] | 8.80 [8.55–8.95] | 11.8 (50) | incremental 50 | 9.41× | 1.14× |
| hub | delete | 0.200% / 0.300% | 93.0 [90.5–96.8] | 82.8 [81.9–84.0] | 88.6 [84.1–93.0] | 114 (50) | rebuild 50 | 0.94× | 1.12× |
| hub | global | 0.150% / 0.200% | 111 [105–122] | 83.2 [81.0–83.7] | 9.25 [8.95–20.1] | 20.9 (50) | incremental 50 | 9.01× | 1.35× |
| hub | local | 0.500% / 0.500% | 108 [97.9–120] | 83.2 [82.0–84.2] | 10.6 [10.4–10.9] | 13.3 (50) | incremental 50 | 7.81× | 1.26× |
| hub | mixed | 0.150% / 0.300% | 99.0 [93.7–103] | 84.2 [81.5–85.3] | 84.5 [83.6–86.2] | 102 (50) | incremental 15, rebuild 35 | 1.00× | 1.19× |
| hub | nonimproving | 0.000% / 0.000% | 97.9 [90.8–104] | 82.1 [80.0–89.9] | 8.50 [8.25–8.65] | 29.8 (50) | incremental 50 | 9.86× | 1.16× |
| chain | decrease | 80.700% / 99.300% | 172 [164–179] | 160 [160–164] | 151 [147–184] | 238 (50) | incremental 50 | 1.10× | 1.06× |
| chain | delete | 69.500% / 92.900% | 171 [162–174] | 159 [158–166] | 159 [158–161] | 181 (50) | rebuild 50 | 1.00× | 1.07× |
| chain | global | 99.650% / 99.800% | 173 [163–175] | 163 [162–168] | 99.2 [95.7–189] | 259 (50) | incremental 50 | 1.59× | 1.05× |
| chain | local | 0.200% / 0.200% | 168 [159–174] | 156 [155–175] | 5.60 [5.35–6.55] | 9.40 (50) | incremental 50 | 28.05× | 1.05× |
| chain | mixed | 0.200% / 91.400% | 169 [162–178] | 161 [158–165] | 41.8 [39.7–42.6] | 168 (50) | incremental 35, rebuild 15 | 7.55× | 1.05× |
| chain | nonimproving | 0.000% / 0.000% | 177 [167–194] | 168 [164–170] | 8.55 [8.10–9.40] | 32.0 (50) | incremental 50 | 19.93× | 1.06× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 77.5 [67.2–81.4] | 32.5 [31.4–33.8] | 35.5 [33.4–35.7] | 49.1 (50) | rebuild 50 | 0.88× | 2.32× |
| ring | insert | n/a | 81.6 [75.2–89.8] | 37.5 [37.0–38.5] | 9.15 [8.75–9.30] | 30.4 (50) | incremental 50 | 4.14× | 2.14× |
| grid | delete | n/a | 63.6 [60.2–65.2] | 27.6 [27.0–31.7] | 29.9 [28.8–30.1] | 43.5 (50) | rebuild 50 | 0.94× | 2.22× |
| grid | insert | n/a | 70.3 [67.8–123] | 34.6 [34.0–39.5] | 9.05 [8.90–9.40] | 23.7 (50) | incremental 50 | 3.84× | 1.98× |
| components | delete | n/a | 71.0 [65.0–76.0] | 29.1 [27.9–31.6] | 32.6 [31.6–33.3] | 50.8 (50) | rebuild 50 | 0.91× | 2.34× |
| components | insert | n/a | 87.0 [77.2–89.8] | 35.5 [34.0–38.6] | 10.8 [10.5–11.2] | 30.8 (50) | incremental 50 | 3.35× | 2.35× |
| hub | delete | n/a | 60.6 [59.6–62.3] | 26.4 [25.5–26.8] | 28.8 [26.9–30.2] | 38.9 (50) | rebuild 50 | 0.90× | 2.25× |
| hub | insert | n/a | 58.4 [57.5–60.1] | 29.2 [27.2–30.2] | 9.20 [8.75–9.45] | 23.6 (50) | incremental 50 | 3.11× | 2.10× |
| chain | delete | n/a | 72.1 [66.3–72.6] | 31.9 [30.8–33.8] | 33.4 [32.5–35.8] | 45.3 (50) | rebuild 50 | 0.93× | 2.24× |
| chain | insert | n/a | 75.2 [74.2–85.0] | 38.5 [37.1–40.1] | 9.00 [8.70–9.60] | 28.3 (50) | incremental 50 | 4.23× | 1.99× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / grid / global: B/C = 0.60× (50 pairs)
- sssp / ring / global: B/C = 0.76× (50 pairs)
- conn / ring / delete: B/C = 0.88× (50 pairs)
- sssp / components / delete: B/C = 0.90× (50 pairs)
- conn / hub / delete: B/C = 0.90× (50 pairs)
- conn / components / delete: B/C = 0.91× (50 pairs)
- conn / chain / delete: B/C = 0.93× (50 pairs)
- sssp / hub / delete: B/C = 0.94× (50 pairs)
- conn / grid / delete: B/C = 0.94× (50 pairs)
- sssp / grid / delete: B/C = 0.95× (50 pairs)
- sssp / ring / delete: B/C = 0.98× (50 pairs)
- sssp / hub / mixed: B/C = 1.00× (50 pairs)
- sssp / chain / delete: B/C = 1.00× (50 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

Materialization: **Not matched across methods in this run** (raw data from before the harness materialized the same output for every method): method A compared every distance or component label with the base version, B and C built the index diff (shortest paths) or only read the component count (connectivity). The materialize column and the workflow totals below therefore do not measure equal work; branch→probe is unaffected.

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 57.7 | 0.20 | 0.00 | 18.1 | 0.10 | 0.20 | 26.6 |
| conn | delete | B | 0.10 | 4.60 | 0.50 | 24.4 | 2.75 | 0.00 | 3.70 |
| conn | delete | C | 0.10 | 4.70 | 0.50 | 27.2 | 2.70 | 0.00 | 3.75 |
| conn | insert | A | 57.8 | 1.60 | 0.00 | 22.9 | 0.10 | 0.20 | 27.1 |
| conn | insert | B | 0.10 | 5.20 | 0.60 | 28.9 | 2.80 | 0.00 | 4.15 |
| conn | insert | C | 0.10 | 5.15 | 0.60 | 0.50 | 2.70 | 0.00 | 3.15 |
| sssp | decrease | A | 46.1 | 0.20 | 0.00 | 77.5 | 0.10 | 0.20 | 22.6 |
| sssp | decrease | B | 0.10 | 4.60 | 0.60 | 108 | 1.40 | 2.60 | 3.70 |
| sssp | decrease | C | 0.10 | 4.35 | 0.50 | 1.55 | 1.40 | 0.50 | 2.90 |
| sssp | delete | A | 45.7 | 0.10 | 0.00 | 76.4 | 0.10 | 0.20 | 22.4 |
| sssp | delete | B | 0.10 | 4.45 | 0.60 | 107 | 1.40 | 2.80 | 3.50 |
| sssp | delete | C | 0.10 | 4.50 | 0.50 | 109 | 1.40 | 2.75 | 3.55 |
| sssp | global | A | 45.5 | 0.70 | 0.00 | 80.0 | 0.10 | 0.30 | 23.4 |
| sssp | global | B | 0.10 | 5.40 | 0.60 | 110 | 1.40 | 19.4 | 4.10 |
| sssp | global | C | 0.10 | 5.40 | 0.60 | 150 | 1.40 | 21.3 | 4.10 |
| sssp | local | A | 44.8 | 0.45 | 0.00 | 77.1 | 0.10 | 0.30 | 23.1 |
| sssp | local | B | 0.10 | 4.80 | 0.60 | 108 | 1.40 | 2.80 | 3.65 |
| sssp | local | C | 0.10 | 4.80 | 0.70 | 2.25 | 1.40 | 1.00 | 3.05 |
| sssp | mixed | A | 44.2 | 0.40 | 0.00 | 77.2 | 0.10 | 0.20 | 22.6 |
| sssp | mixed | B | 0.10 | 5.50 | 1.80 | 108 | 1.40 | 2.40 | 4.00 |
| sssp | mixed | C | 0.10 | 5.25 | 1.60 | 107 | 1.40 | 2.30 | 3.60 |
| sssp | nonimproving | A | 45.2 | 0.70 | 0.00 | 80.4 | 0.10 | 0.30 | 23.4 |
| sssp | nonimproving | B | 0.10 | 5.70 | 0.85 | 111 | 1.40 | 2.20 | 4.45 |
| sssp | nonimproving | C | 0.10 | 5.50 | 0.95 | 1.00 | 1.40 | 0.10 | 3.40 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

Not a like-for-like total: the materialization of this run's raw data differs per method (see the phase breakdown).

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 60 | 9.2 [9.0–9.6] | 8.9 [8.7–9.1] | 5.9 [5.6–6.1] | 1.57× | 1.51× | 1.0 | 71.5 | 14 scenarios |
| sssp | grid | 60 | 8.8 [8.5–9.0] | 7.9 [7.7–8.3] | 5.6 [5.4–6.7] | 1.57× | 1.41× | 1.0 | 69.7 | 15 scenarios |
| sssp | components | 60 | 4.9 [4.3–4.9] | 2.6 [2.2–2.6] | 2.0 [1.9–2.3] | 2.47× | 1.29× | 1.0 | 63.9 | 15 scenarios |
| sssp | hub | 60 | 8.1 [7.6–8.4] | 6.6 [6.4–7.1] | 3.4 [3.3–3.6] | 2.40× | 1.95× | 1.0 | 95.4 | 10 scenarios |
| sssp | chain | 60 | 12.5 [11.4–12.8] | 12.5 [11.7–13.1] | 7.3 [7.2–8.9] | 1.72× | 1.71× | 0.9 | 102.2 | 10 scenarios |
| conn | ring | 20 | 2.5 [2.3–2.9] | 1.8 [1.7–1.8] | 1.5 [1.5–1.6] | 1.61× | 1.16× | 0.7 | 83.8 | 9 scenarios |
| conn | grid | 20 | 2.0 [2.0–2.6] | 1.4 [1.3–1.5] | 1.1 [1.1–1.1] | 1.85× | 1.23× | 0.4 | 69.7 | 7 scenarios |
| conn | components | 20 | 2.4 [2.4–2.6] | 1.7 [1.7–1.8] | 1.5 [1.5–1.6] | 1.59× | 1.14× | 0.8 | 83.5 | 10 scenarios |
| conn | hub | 20 | 2.0 [1.9–2.0] | 1.4 [1.3–1.4] | 1.2 [1.1–1.2] | 1.69× | 1.17× | 0.5 | 65.1 | 8 scenarios |
| conn | chain | 20 | 2.4 [2.3–2.4] | 1.8 [1.8–1.9] | 1.5 [1.5–1.5] | 1.56× | 1.21× | 0.8 | 80.1 | 10 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| conn | chain | B | 30 | 78.1% / 68.8% | 99.0% / 99.0% | n/a |
| conn | chain | C | 30 | 78.1% / 68.8% | 99.0% / 99.0% | n/a |
| conn | components | B | 30 | 79.7% / 68.8% | 99.0% / 99.0% | n/a |
| conn | components | C | 30 | 79.7% / 68.8% | 99.0% / 99.0% | n/a |
| conn | grid | B | 30 | 71.9% / 68.8% | 99.0% / 99.0% | n/a |
| conn | grid | C | 30 | 71.9% / 68.8% | 99.0% / 99.0% | n/a |
| conn | hub | B | 30 | 71.9% / 68.8% | 99.0% / 99.0% | n/a |
| conn | hub | C | 30 | 71.9% / 68.8% | 99.0% / 99.0% | n/a |
| conn | ring | B | 30 | 75.0% / 68.8% | 99.0% / 99.0% | n/a |
| conn | ring | C | 30 | 75.0% / 68.8% | 99.0% / 99.0% | n/a |
| sssp | chain | B | 90 | 79.7% / 71.9% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | chain | C | 90 | 79.7% / 71.9% | 99.5% / 99.5% | 15.6% / 0.0% |
| sssp | components | B | 90 | 75.0% / 68.8% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | components | C | 90 | 75.0% / 68.8% | 99.5% / 99.5% | 25.0% / 0.0% |
| sssp | grid | B | 90 | 75.0% / 71.9% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | grid | C | 90 | 75.0% / 71.9% | 99.5% / 99.5% | 50.0% / 0.0% |
| sssp | hub | B | 90 | 75.0% / 68.8% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | hub | C | 90 | 75.0% / 68.8% | 99.5% / 99.5% | 92.2% / 0.0% |
| sssp | ring | B | 90 | 78.1% / 71.9% | 99.5% / 99.5% | 0.0% / 0.0% |
| sssp | ring | C | 90 | 78.1% / 71.9% | 99.5% / 99.5% | 82.8% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 104 | 89.5 | 133.9 KiB | 5.5 MiB | 6.6 MiB | 111.0 KiB (10) | 21.5 KiB |
| sssp | ring | B | 1,022 | 135 | 375.3 KiB | 6.1 MiB | 6.4 MiB | 29.1 KiB (10) | 34.9 KiB |
| sssp | ring | C | 1,023 | 137 | 375.3 KiB | 6.2 MiB | 6.3 MiB | 20.1 KiB (10) | 35.5 KiB |
| sssp | grid | A | 103 | 74.6 | 134.1 KiB | 5.5 MiB | 6.7 MiB | 111.4 KiB (10) | 21.5 KiB |
| sssp | grid | B | 1,002 | 116 | 375.6 KiB | 6.1 MiB | 6.4 MiB | 29.6 KiB (10) | 34.9 KiB |
| sssp | grid | C | 1,059 | 120 | 375.6 KiB | 6.2 MiB | 6.4 MiB | 19.4 KiB (10) | 35.4 KiB |
| sssp | components | A | 105 | 13.1 | 133.0 KiB | 5.5 MiB | 6.6 MiB | 110.6 KiB (10) | 21.5 KiB |
| sssp | components | B | 1,074 | 30.8 | 360.3 KiB | 6.1 MiB | 6.1 MiB | 14.7 KiB (10) | 34.9 KiB |
| sssp | components | C | 1,040 | 29.6 | 360.3 KiB | 6.1 MiB | 6.1 MiB | 13.7 KiB (10) | 35.4 KiB |
| sssp | hub | A | 97.4 | 64.8 | 142.2 KiB | 5.8 MiB | 7.0 MiB | 112.7 KiB (10) | 21.5 KiB |
| sssp | hub | B | 1,049 | 101 | 376.5 KiB | 6.3 MiB | 6.5 MiB | 38.5 KiB (10) | 34.9 KiB |
| sssp | hub | C | 1,012 | 99.7 | 376.5 KiB | 6.3 MiB | 6.5 MiB | 23.4 KiB (10) | 35.5 KiB |
| sssp | chain | A | 114 | 135 | 132.3 KiB | 5.5 MiB | 6.6 MiB | 109.2 KiB (10) | 21.5 KiB |
| sssp | chain | B | 994 | 185 | 372.9 KiB | 6.2 MiB | 6.5 MiB | 28.6 KiB (10) | 34.9 KiB |
| sssp | chain | C | 1,025 | 183 | 372.9 KiB | 6.2 MiB | 6.4 MiB | 22.7 KiB (10) | 35.4 KiB |
| conn | ring | A | 218 | 28.1 | 240.0 KiB | 5.7 MiB | 7.5 MiB | 185.0 KiB (10) | 21.3 KiB |
| conn | ring | B | 928 | 48.7 | 349.8 KiB | 6.3 MiB | 6.3 MiB | 21.7 KiB (10) | 23.8 KiB |
| conn | ring | C | 942 | 46.0 | 349.8 KiB | 6.3 MiB | 6.3 MiB | 17.3 KiB (10) | 24.3 KiB |
| conn | grid | A | 137 | 26.3 | 149.6 KiB | 5.3 MiB | 6.7 MiB | 124.4 KiB (10) | 21.3 KiB |
| conn | grid | B | 561 | 43.4 | 304.5 KiB | 5.7 MiB | 5.7 MiB | 21.1 KiB (10) | 23.8 KiB |
| conn | grid | C | 572 | 42.7 | 304.5 KiB | 5.6 MiB | 5.7 MiB | 16.8 KiB (10) | 24.3 KiB |
| conn | components | A | 198 | 25.3 | 234.4 KiB | 5.6 MiB | 7.5 MiB | 180.4 KiB (10) | 21.3 KiB |
| conn | components | B | 950 | 45.8 | 346.3 KiB | 6.2 MiB | 6.3 MiB | 21.2 KiB (10) | 23.8 KiB |
| conn | components | C | 962 | 43.4 | 346.3 KiB | 6.3 MiB | 6.3 MiB | 17.8 KiB (10) | 24.3 KiB |
| conn | hub | A | 168 | 19.1 | 203.6 KiB | 5.7 MiB | 7.1 MiB | 158.0 KiB (10) | 21.3 KiB |
| conn | hub | B | 658 | 39.9 | 329.7 KiB | 5.9 MiB | 6.0 MiB | 24.2 KiB (10) | 23.8 KiB |
| conn | hub | C | 650 | 38.0 | 329.7 KiB | 5.9 MiB | 6.0 MiB | 19.8 KiB (10) | 24.3 KiB |
| conn | chain | A | 193 | 26.3 | 235.7 KiB | 5.6 MiB | 7.5 MiB | 181.6 KiB (10) | 21.3 KiB |
| conn | chain | B | 964 | 46.0 | 347.2 KiB | 6.2 MiB | 6.2 MiB | 21.3 KiB (10) | 23.8 KiB |
| conn | chain | C | 940 | 45.0 | 347.2 KiB | 6.2 MiB | 6.2 MiB | 17.0 KiB (10) | 24.3 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH smoke:END -->

## Analytics indexes (0.3)

Runs `indexes-standard-20261221` (strong components, triangles, core numbers) and
`indexes-standard-flow-20261221b` (maximum flow). Profile `standard`: 50,000 vertices and 300,000
requested edges, 191,248–300,000 logical ones depending on the workload ([graph
sizes](#graph-sizes-of-the-published-runs); directed for strong components and flows, undirected
for triangles and cores), 100
scenarios per cohort with 30 random edge insertions (`insert`) or deletions (`delete`) each, seed
20261220, 1 warm-up and 5 measured process repetitions; Windows 11, i7-12700K (20 threads),
`x86_64-pc-windows-gnu`. The source of `max flow` is the workload's source vertex and the sink the
vertex `n/2` positions further on. The flow results of the first run were superseded twice: by
`indexes-standard-flow-20261221` after Dinic phases stopped counting against the update budget,
then by `indexes-standard-flow-20261221b` after a review found that repair searches over cached
adjacency lists were not charged to the budget and that the cut-reuse search order depended on
hash order (both fixed and covered by tests). In the last two runs every flow scenario was
incremental and the speedup ranges of eight of the ten cells overlap; the insertion speedups on
`grid` and `ring` were lower in the second run, beyond the spread of either run: 11,011×
(10,683–11,545) → 9,739× (9,219–10,224) and 10,208× (9,609–10,553) → 9,200× (8,834–9,372), with
the median update at 9 and 10 µs instead of 8 µs. The table shows the second run.

Method: each process (`chronograph-bench indexes`) builds the base version and its index once;
per scenario it branches the base, applies the edits, commits, then times a fresh build on the
target (B) and `base_index.at(target)` with the dynamic policy (C) back to back, alternating which
runs first. Outside the timed blocks every C result is compared with the B result (component
partition, per-node triangle counts, core numbers, flow value and minimal cut) and a difference
aborts the process: all 180 processes of the three runs (36,000 scenarios, warm-ups included)
finished without one. `scripts/bench_indexes.py` writes the speedup table only when every process
of a run, warm-ups included, succeeded, verified its results and measured its slot (index,
workload, repetition, seed, generator) in possible times, with the same graph, scenarios and counted
work in every repetition; otherwise its summary lists the problems and no speedups (`--report`
re-checks a run directory: the two quoted runs pass, the superseded one whose updates depended on hash
order does not). Speedup = sum of B / sum of C over the cohort's 100 scenarios in one process, median
(min–max) over the 5 repetitions; B and C columns are per-scenario percentiles pooled over the
repetitions; *incremental* is the share of scenarios C completed without a rebuild.

| index | workload | cohort | speedup B/C | B p50 (µs) | C p50 (µs) | C p95 (µs) | incremental |
|---|---|---|---:|---:|---:|---:|---:|
| strong components | ring | insert | 494 (475–542) | 7,816 | 15 | 24 | 100% |
| strong components | ring | delete | 0.64 (0.64–0.66) | 7,241 | 11,197 | 13,612 | 0% |
| strong components | grid | insert | 482 (401–494) | 8,073 | 17 | 27 | 100% |
| strong components | grid | delete | 117 (108–119) | 8,110 | 68 | 111 | 100% |
| strong components | components | insert | 0.77 (0.76–0.80) | 8,486 | 10,961 | 14,706 | 0% |
| strong components | components | delete | 8.36 (8.24–8.66) | 7,256 | 524 | 3,330 | 100% |
| strong components | hub | insert | 713 (608–773) | 12,027 | 18 | 28 | 100% |
| strong components | hub | delete | 2.43 (2.36–2.46) | 12,012 | 3,710 | 14,606 | 86% |
| strong components | chain | insert | 0.66 (0.65–0.67) | 6,461 | 9,945 | 12,217 | 0% |
| strong components | chain | delete | 850 (846–878) | 10,424 | 12 | 17 | 100% |
| triangles | ring | insert | 367 (359–408) | 25,215 | 83 | 109 | 100% |
| triangles | ring | delete | 305 (301–336) | 24,444 | 96 | 125 | 100% |
| triangles | grid | insert | 281 (260–302) | 11,714 | 38 | 71 | 100% |
| triangles | grid | delete | 177 (170–183) | 11,569 | 63 | 102 | 100% |
| triangles | components | insert | 359 (355–361) | 23,070 | 81 | 104 | 100% |
| triangles | components | delete | 284 (277–287) | 22,946 | 99 | 130 | 100% |
| triangles | hub | insert | 957 (940–985) | 61,679 | 78 | 107 | 100% |
| triangles | hub | delete | 713 (693–745) | 61,765 | 102 | 152 | 100% |
| triangles | chain | insert | 419 (417–426) | 19,887 | 54 | 72 | 100% |
| triangles | chain | delete | 267 (261–271) | 19,730 | 79 | 102 | 100% |
| core numbers | ring | insert | 88.8 (85.6–89.6) | 7,442 | 83 | 131 | 100% |
| core numbers | ring | delete | 48.8 (47.3–50.0) | 7,219 | 145 | 228 | 100% |
| core numbers | grid | insert | 70.2 (68.0–71.2) | 5,999 | 81 | 153 | 100% |
| core numbers | grid | delete | 59.3 (57.7–60.1) | 5,712 | 90 | 181 | 100% |
| core numbers | components | insert | 77.7 (74.9–78.0) | 7,732 | 95 | 163 | 100% |
| core numbers | components | delete | 53.6 (53.0–54.5) | 7,389 | 138 | 202 | 100% |
| core numbers | hub | insert | 17.6 (17.3–18.1) | 8,653 | 496 | 798 | 100% |
| core numbers | hub | delete | 18.3 (17.5–18.4) | 8,474 | 461 | 816 | 100% |
| core numbers | chain | insert | 26.1 (25.8–26.9) | 6,047 | 68 | 2,147 | 100% |
| core numbers | chain | delete | 26.5 (26.2–26.7) | 5,987 | 96 | 322 | 100% |
| max flow | ring | insert | 9,200 (8,834–9,372) | 77,555 | 10 | 16 | 100% |
| max flow | ring | delete | 64.1 (54.0–65.5) | 70,923 | 20 | 2,810 | 100% |
| max flow | grid | insert | 9,739 (9,219–10,224) | 86,070 | 9 | 17 | 100% |
| max flow | grid | delete | 1,790 (1,588–1,954) | 46,295 | 19 | 72 | 100% |
| max flow | components | insert | 0.89 (0.87–0.90) | 53,766 | 61,543 | 101,209 | 100% |
| max flow | components | delete | 1.00 (0.97–1.01) | 2,378 | 2,378 | 3,601 | 100% |
| max flow | hub | insert | 5,362 (5,057–5,489) | 89,527 | 19 | 28 | 100% |
| max flow | hub | delete | 2.22 (2.18–2.28) | 86,565 | 38,523 | 51,660 | 100% |
| max flow | chain | insert | 38,578 (36,782–40,602) | 349,739 | 10 | 16 | 100% |
| max flow | chain | delete | 2,655 (2,444–2,763) | 211,064 | 29 | 317 | 100% |

Reading the table:

- **Triangles** (177–957×) and **core numbers** (17.6–88.8×) were incremental in every scenario.
  Core maintenance gains least on `hub`, where every visit of a hub scans its large neighborhood.
- **Maximum flow.** Insertions on `ring`, `grid`, `hub` and `chain` were proved by cut reuse in
  9–19 µs (median) against 78–350 ms for a fresh Dinic (5,362–38,578×); deletions were
  repaired 64.1–2,655× faster on `ring`, `grid` and `chain` and 2.22× on `hub`. On `components`
  the source and the sink start in different components, so the flow is 0: insertions that
  connect them leave no flow to reuse and the update is 0.89× of a fresh build; deletions
  break even (1.00×). In the first run, which still charged Dinic phases to the update budget,
  29% of those insertions rebuilt after most of a solve and the cell measured 0.60×.
- **Strong components.** Insertions on `ring`, `grid` and `hub` were 482–713× faster, deletions
  850× (`chain`), 117× (`grid`), 8.4× (`components`) and 2.4× (`hub`, where 14% of the scenarios
  rebuild). Three cells lose, each with a recorded reason: on `chain` and `components` random back
  arcs close cycles through much of the graph, the ordered searches exceed their budget and every
  scenario rebuilds (0.66× and 0.77×); on `ring` a deleted ring arc forces a bypass search around
  the whole ring (0.64×). These cases were addressed after the run, with certificates among other
  changes ([below](#changes-after-these-runs-issue-8)).

Rebuild reasons over the 500 measured scenarios of each cell (node names elided):

- strong components / chain / insert: 500× ordered searches for inserted arcs exceeded their budget (a quarter of the graph)
- strong components / components / insert: 500× ordered searches for inserted arcs exceeded their budget (a quarter of the graph)
- strong components / hub / delete: 60× removals split strongly connected components holding … nodes (more than half of the graph); 10× search for another path from … to … exceeded its budget
- strong components / ring / delete: 490× search for another path from … to … exceeded its budget; 10× removals split strongly connected components holding … nodes (more than half of the graph)

### Changes after these runs (issue #8)

The table and the rebuild reasons above describe the code these runs measured. The four slower
cells were addressed afterwards ([decision 60](decisions.md)):

- **Strong components, deletions.** Every multi-node component keeps a certificate, an out-tree
  and an in-tree taken from the Tarjan run that found it, and a removed tree arc is replaced in
  `O(degree)` by an arc to or from a node closer to the root; the bypass search runs only when no
  such arc exists. On `ring` a removed ring arc is replaced by the chords next to it instead of a
  search around the ring.
- **Strong components, insertions.** Multi-node components keep boundary lists, so the ordered
  searches cross the ten 5,000-node components of `components` through their few members with
  arcs to other components. On `chain` every update closes cycles through most of the chain and
  has to rewrite most union-find entries, which no incremental method makes cheaper than a
  rebuild; arcs across a quarter of the topological order are now processed first with a budget
  of a sixty-fourth of the graph, so such an update rebuilds after little work instead of after a
  quarter of the graph. An arc against the order out of a component that no arc enters (a new
  node, for example) or into one that no arc leaves moves that end next to the other one without
  a search, so the smaller budget does not turn such arcs into rebuilds.
- **Maximum flow.** On `components` the flow is 0, so nothing can be reused once the source
  reaches the sink. The search from the new arcs now gets an eighth of a level search over the old
  source side, and the update then solves from zero and reports a rebuild with that reason
  (before, the same solve was reported as incremental).

Deterministic counters of the same graphs and plans, before (repetition 1 of the runs above) and
after (run `issue8-counters-gen-v1`, `scripts/bench_indexes.py --profile standard --indexes
scc,flow --reps 1 --warmup 0 --generator gen-v1`, every result verified against the fresh build).
*Work C/B* is the number of adjacency entries an update examined, an abandoned attempt included,
over those the fresh build examined, summed over the cohort's 100 scenarios. It does not depend on
the machine's load; the times of that run are not reported because other builds ran on the host.
The fresh builds examine exactly the same entries as before (they also record the certificates
and boundary lists, a cost only a timed run can show). Strong-component and flow cells not listed
did not change.

| index | workload | cohort | incremental before | incremental after | work C/B before | work C/B after |
|---|---|---|---:|---:|---:|---:|
| strong components | ring | delete | 0% | 80% | 1.2867 | 0.2350 |
| strong components | components | insert | 0% | 100% | 1.2917 | 0.0027 |
| strong components | chain | insert | 0% | 0% | 1.2931 | 1.0183 |
| max flow | components | insert | 100% | 6% | 1.0900 | 1.0022 |
| strong components | hub | delete | 86% | 88% | 0.3534 | 0.1286 |
| strong components | components | delete | 100% | 100% | 0.0407 | 0.0269 |
| strong components | grid | delete | 100% | 100% | 0.0019 | 0.0001 |

The remaining rebuilds: on `chain` every update rebuilds, now after 1.8% of a fresh build's work
instead of 29%, and zero-flow insertions on `components` solve from zero after 0.2% more work than
a fresh solve; neither can be faster than a fresh build. On `ring`, 8 updates remove arcs that
split nodes off the 50,000-node component (more than half of the graph) and 12 remove a tree arc
at the start or the end of the depth-first order, where every replacement wraps around the ring,
so the bypass search exceeds its budget. On `hub`, 12 updates split spokes off the giant
component. Detaching single nodes from a certified component is deferred
([research](research.md#evaluated-and-deferred)). The [0.4.0 runs](#040-index-runs)
repeat the timed runs.

### Minimum spanning forest cohort

`chronograph-bench indexes --index msf` (and `scripts/bench_indexes.py`, whose default index list
now includes `msf`) measures `SpanningForest` with the same method, workloads, `insert` and
`delete` cohorts, seed and verification as the other analytics indexes, on the undirected
version of each workload: every incremental forest is compared with a fresh build (total weight
and every edge) outside the timed blocks. Inserted edges get random weights 1–9 and exercise the
cycle rule; deleted edges are random existing edges, so on the `standard` profile about one in
six is a forest edge that exercises the cut rule (the others change nothing). Besides
`c_scanned_edges` (entries read by the cut rule), each record of this index carries
`c_tree_steps`, the parent links its path searches and re-rootings read or rewrote: the
deterministic work behind each timing, which the work ratio (C/B) of `scripts/bench_indexes.py`
adds to the entries, as the index's budget does. Run `indexes-standard-20261222` [measured
this cohort](#040-index-runs). The `chain`
workload is the expected adverse case: its forest is the chain itself, so a random insertion walks
a third of the graph on average and a deleted chain edge leaves two long halves, and most deletion
scenarios exhaust the budget and rebuild with that reason.

### Dominator trees: method and cohorts

`scripts/bench_indexes.py` measures the dominator index (`dom`) like the indexes above — a fresh
build (B) against `base_index.at(target)` with the dynamic policy (C) on the same branch, every C
tree compared with B's — on the five directed workloads, rooted at the workload's source vertex,
and on `cfg`, a control-flow workload that the script runs for `dom` only. `cfg` consists of
procedures of 128 vertices called by one entry (vertex 0); each procedure is a fall-through chain
cut into regions of 16 vertices, and the extra arcs that bring the graph to its edge count
(forward branches, early exits, loop back edges) stay inside one region, so every region head
dominates the rest of its procedure and each procedure's tree is a chain of region heads with
small subtrees, as in structured code. The `insert` cohort adds random arcs between random
vertices and the `delete` cohort removes random existing edges, as for the other indexes; on `cfg`
a random arc usually joins two procedures, moving the subtree of its head inside its procedure.

Run `indexes-standard-20261222` [measured these cohorts](#040-index-runs). Before it, a 10-scenario check of
the plan (`chronograph-bench indexes --profile standard --index dom --scenarios 10`, seed
20261220, `gen-v2`) recorded these deterministic counters (adjacency entries examined, median
over the scenarios): on `ring`, `grid`, `hub` and `chain`, whose dominator trees are shallow, every
insertion scenario was incremental and examined 0–3 entries, while every deletion scenario rebuilt
("removals affect dominator subtrees holding more than half of the … reachable nodes", decided
before any search); on `components` insertions wake whole components and rebuilt over the work
budget (about 755,000 entries, the abandoned attempt included, against 600,054 for a fresh build),
and deletions rebuilt under the half-of-the-tree rule; on `cfg` every scenario was incremental,
examining 12,879 entries per insertion scenario and 36,911 per deletion scenario, against 600,060
and 599,940 for fresh builds of the same versions.

### 0.4.0 index runs

Runs `indexes-standard-20261222-base` and `indexes-standard-20261222`, on the same day, back to back after the
[0.4.0 standard runs](#040-runs-after-issues-5-8-and-11):
`indexes-standard-20261222-base` measured the code before the issue work (commit `ec08577`:
strong components, triangles, core numbers, maximum flow) and `indexes-standard-20261222` the merged
0.4.0 code (commit `58a0011`: the same four, the [spanning forest](#minimum-spanning-forest-cohort)
and the [dominator trees](#dominator-trees-method-and-cohorts), the latter also on `cfg`), both
with `scripts/bench_indexes.py --profile standard --generator gen-v1` (the plans of the runs above),
the method and the seed above, 1 warm-up and 5 measured repetitions; every incremental result was
verified against the fresh build and both runs pass `--report`. An unrelated Node.js test process of
another project kept one of the 20 hardware threads busy during both runs (see the run hygiene note
under [Findings](#findings)).

| index | workload | cohort | speedup B/C before | speedup B/C after | C p50 (µs) before → after | incremental before → after |
|---|---|---|---:|---:|---:|---:|
| strong components | ring | insert | 496 (483–567) | 472 (467–480) | 14.6 → 13.9 | 100% → 100% |
| strong components | ring | delete | 0.63 (0.62–0.66) | 4.33 (4.28–4.41) | 10,866 → 22.4 | 0% → 80% |
| strong components | grid | insert | 481 (475–484) | 470 (413–500) | 15.1 → 14.8 | 100% → 100% |
| strong components | grid | delete | 116 (109–117) | 279 (275–283) | 62.7 → 23.6 | 100% → 100% |
| strong components | components | insert | 0.75 (0.75–0.78) | 77.9 (74.7–80.1) | 10,156 → 97.2 | 0% → 100% |
| strong components | components | delete | 8.59 (8.49–8.65) | 21.1 (20.8–21.4) | 490 → 50.2 | 100% → 100% |
| strong components | hub | insert | 687 (676–714) | 672 (656–718) | 16.5 → 15.4 | 100% → 100% |
| strong components | hub | delete | 2.51 (2.44–2.57) | 7.69 (7.56–8.06) | 3,615 → 171 | 87% → 88% |
| strong components | chain | insert | 0.65 (0.65–0.66) | 0.95 (0.95–0.96) | 9,690 → 6,693 | 0% → 0% |
| strong components | chain | delete | 859 (845–867) | 785 (779–815) | 11.8 → 11.4 | 100% → 100% |
| triangles | ring | insert | 138 (135–141) | 139 (129–141) | 44.2 → 43.9 | 100% → 100% |
| triangles | ring | delete | 116 (109–121) | 115 (114–124) | 50.9 → 51.8 | 100% → 100% |
| triangles | grid | insert | 154 (142–160) | 160 (147–174) | 30.9 → 31.1 | 100% → 100% |
| triangles | grid | delete | 93.0 (87.9–102) | 95.1 (90.9–113) | 52.8 → 51.0 | 100% → 100% |
| triangles | components | insert | 135 (121–144) | 137 (134–146) | 44.2 → 43.7 | 100% → 100% |
| triangles | components | delete | 108 (107–118) | 111 (106–117) | 54.9 → 54.3 | 100% → 100% |
| triangles | hub | insert | 125 (124–132) | 128 (122–137) | 43.2 → 46.5 | 100% → 100% |
| triangles | hub | delete | 92.2 (89.3–98.9) | 88.0 (81.5–91.2) | 60.4 → 63.8 | 100% → 100% |
| triangles | chain | insert | 193 (190–198) | 195 (190–203) | 36.2 → 36.4 | 100% → 100% |
| triangles | chain | delete | 118 (116–120) | 121 (118–122) | 63.0 → 61.5 | 100% → 100% |
| core numbers | ring | insert | 85.4 (82.9–86.4) | 70.9 (67.9–72.7) | 81.5 → 102 | 100% → 100% |
| core numbers | ring | delete | 46.9 (46.6–47.9) | 43.3 (42.4–43.6) | 142 → 164 | 100% → 100% |
| core numbers | grid | insert | 69.5 (68.0–70.4) | 49.3 (47.8–50.0) | 76.6 → 117 | 100% → 100% |
| core numbers | grid | delete | 57.2 (56.5–58.9) | 50.5 (48.6–52.1) | 91.2 → 112 | 100% → 100% |
| core numbers | components | insert | 71.7 (69.0–75.0) | 61.3 (60.7–63.5) | 99.2 → 120 | 100% → 100% |
| core numbers | components | delete | 50.8 (49.8–51.1) | 45.4 (44.1–48.3) | 143 → 163 | 100% → 100% |
| core numbers | hub | insert | 17.1 (16.7–17.7) | 17.0 (16.8–17.6) | 477 → 504 | 100% → 100% |
| core numbers | hub | delete | 17.9 (17.5–18.4) | 17.8 (17.7–17.9) | 434 → 461 | 100% → 100% |
| core numbers | chain | insert | 24.8 (24.7–25.2) | 23.3 (22.8–23.6) | 66.6 → 95.8 | 100% → 100% |
| core numbers | chain | delete | 24.7 (24.5–25.5) | 23.6 (23.0–24.0) | 92.3 → 103 | 100% → 100% |
| max flow | ring | insert | 9,561 (9,437–9,815) | 9,307 (8,917–9,521) | 9.35 → 9.80 | 100% → 100% |
| max flow | ring | delete | 57.1 (54.8–58.3) | 55.9 (54.2–60.2) | 20.6 → 22.0 | 100% → 100% |
| max flow | grid | insert | 10,540 (10,137–11,230) | 10,447 (9,378–10,896) | 8.80 → 9.20 | 100% → 100% |
| max flow | grid | delete | 1,734 (1,640–1,779) | 1,818 (1,752–1,874) | 20.1 → 20.0 | 100% → 100% |
| max flow | components | insert | 0.92 (0.91–0.93) | 0.99 (0.97–1.00) | 58,151 → 53,121 | 100% → 6% |
| max flow | components | delete | 0.99 (0.98–1.01) | 1.01 (0.96–1.04) | 2,582 → 2,591 | 100% → 100% |
| max flow | hub | insert | 8,888 (8,636–9,566) | 8,774 (8,077–9,439) | 10.5 → 11.1 | 100% → 100% |
| max flow | hub | delete | 2.23 (2.15–2.26) | 2.09 (2.02–2.12) | 39,619 → 42,200 | 100% → 100% |
| max flow | chain | insert | 40,330 (38,429–42,424) | 39,093 (37,090–39,624) | 9.25 → 9.90 | 100% → 100% |
| max flow | chain | delete | 2,665 (2,641–2,730) | 2,577 (2,377–2,702) | 29.5 → 28.6 | 100% → 100% |

- **The four cells of issue #8.** Deleting ring arcs inside the giant strong component is repaired
  in 80% of the scenarios (0.63× → 4.33×) and insertions on `components` cross the components
  through their boundary lists (0.75× → 77.9×). Zero-flow insertions on `components` now solve from
  zero and say so (incremental 100% → 6%; 0.92× → 0.99×). Insertions on `chain` still rebuild in
  every scenario, after a search bounded by a sixty-fourth of the graph instead of a quarter
  (0.65× → 0.95×): no incremental method beats a rebuild there.
- **Other strong-component cells.** Deletions on `components`, `grid` and `hub` gained 2.4–3.1× in
  B/C: certificate repairs instead of bypass searches cut their C medians from 490, 62.7 and
  3,615 µs to 50.2, 23.6 and 171 µs. Fresh builds became 2–19% faster in nine of the ten cells
  (3.5% slower for `chain` insertions), which lowers the ratios of cells whose updates did not
  change (`chain` deletions 859× → 785×).
- **Core numbers** are slower to update in every cell (C +6% to +53%; B/C 17.0–70.9× after,
  17.1–85.4× before) and they did not change: the cost comes from the node-trie leaves of 8 entries
  of [decision 63](decisions.md), which put neighbouring nodes in four times as many leaves. In
  interleaved checks on `grid`, `chain` and `ring` (2 rounds × 2 repetitions per variant), leaves
  of 32 entries with the new adjacency blocks brought the update times back to the base code
  (`chain` insertions 67.7 µs against 67.8 µs) and leaves of 16 entries were 23% slower than 32
  (geometric mean of the six cells; 8 entries: 28%), for a third less graph storage per retained
  branch instead of half. Decision 63 keeps 8 entries.
- **Triangles and maximum flow** stayed within 9% (C medians), as their updates read few nodes.

The new cohorts (run `indexes-standard-20261222`; *work C/B* counts the parent links the spanning
forest read or rewrote with its adjacency entries):

| index | workload | cohort | speedup B/C | B p50 (µs) | C p50 (µs) | C p95 (µs) | incremental | work C/B |
|---|---|---|---:|---:|---:|---:|---:|---:|
| spanning forest | ring | insert | 74.6 (72.2–75.6) | 18,833 | 257 | 301 | 100% | 0.0094 |
| spanning forest | ring | delete | 28.3 (26.8–29.8) | 18,729 | 92.7 | 2,916 | 100% | 0.0277 |
| spanning forest | grid | insert | 27.7 (27.6–27.7) | 13,845 | 500 | 606 | 100% | 0.0370 |
| spanning forest | grid | delete | 12.8 (12.6–13.0) | 13,657 | 152 | 4,632 | 100% | 0.0780 |
| spanning forest | components | insert | 55.9 (54.7–56.3) | 18,587 | 330 | 423 | 100% | 0.0124 |
| spanning forest | components | delete | 102 (101–102) | 17,990 | 82.3 | 764 | 100% | 0.0073 |
| spanning forest | hub | insert | 240 (233–244) | 16,793 | 70.1 | 83.2 | 100% | 0.0013 |
| spanning forest | hub | delete | 498 (456–508) | 16,764 | 33.1 | 51.5 | 100% | 0.0003 |
| spanning forest | chain | insert | 1.45 (1.44–1.45) | 16,431 | 11,116 | 16,092 | 100% | 0.7248 |
| spanning forest | chain | delete | 0.63 (0.62–0.63) | 16,468 | 27,929 | 29,609 | 8% | 1.9751 |
| dominator trees | ring | insert | 442 (433–448) | 10,040 | 23.9 | 33.3 | 100% | 0.0000 |
| dominator trees | ring | delete | 0.99 (0.98–1.00) | 8,750 | 8,907 | 10,580 | 0% | 1.0000 |
| dominator trees | grid | insert | 466 (459–472) | 9,869 | 23.0 | 30.8 | 100% | 0.0000 |
| dominator trees | grid | delete | 0.99 (0.99–1.02) | 9,852 | 9,913 | 12,553 | 0% | 1.0000 |
| dominator trees | components | insert | 0.80 (0.80–0.82) | 11,441 | 14,371 | 17,489 | 8% | 1.2764 |
| dominator trees | components | delete | 1.03 (1.03–1.04) | 799 | 804 | 895 | 4% | 0.9600 |
| dominator trees | hub | insert | 705 (692–711) | 16,578 | 26.2 | 36.5 | 100% | 0.0000 |
| dominator trees | hub | delete | 1.01 (1.00–1.01) | 16,078 | 16,090 | 20,251 | 0% | 1.0000 |
| dominator trees | chain | insert | 366 (357–368) | 8,298 | 23.2 | 36.3 | 100% | 0.0000 |
| dominator trees | chain | delete | 0.99 (0.99–1.00) | 7,424 | 7,484 | 9,236 | 0% | 1.0000 |
| dominator trees | cfg | insert | 15.2 (15.0–15.2) | 7,431 | 489 | 623 | 100% | 0.0209 |
| dominator trees | cfg | delete | 4.42 (4.31–4.57) | 7,244 | 1,366 | 3,085 | 96% | 0.1004 |

The adverse cells are those the method sections predict: the spanning forest on `chain` (its
forest is the chain: insertions walk a third of the graph, 1.45×, and 92% of the deletions exceed
the work budget and rebuild, 0.63×), dominator-tree deletions on the shallow trees of `ring`,
`grid`, `hub`, `chain` and `components` (a removal under the root affects more than half of the
tree, so the update rebuilds before any search: 0.99–1.03×), and dominator-tree insertions on
`components` (insertions that make whole components reachable exceed the work budget in 92% of the
scenarios: 0.80×). On `cfg` dominator updates were 15.2× (insertions) and 4.42× (deletions) faster
than fresh builds.

### 0.5 against 0.4.0

A check that the work on 0.5 has not made the indexes slower: 0.4.0 (commit `58a0011`) and 0.5 (commit
`f04804bf`) ran one after the other in the same night, on the performance cores and without other builds. Every
result was verified. All ratios are 0.5 over 0.4.0, geometric means over workload × cohort cells, so
below 1 is faster.

Shortest paths and connectivity, runs `standard-20261228-04` and `standard-20261228-05` (`scripts/bench.py --profile
standard --families stream --reps 2 --warmup 0 --generator gen-v2`), median branch→probe time. Method A does not
use the library, so its ratio shows how much the machine drifted:

| kind | cells | A: copy | B: fresh index on a branch | C: index moved to the branch |
|---|---:|---:|---:|---:|
| shortest paths | 30 | 0.97 (0.87–1.03) | 0.98 (0.92–1.02) | 0.98 (0.86–1.08) |
| connectivity | 10 | 0.97 (0.90–1.01) | 0.98 (0.87–1.03) | 1.01 (0.87–1.06) |

The analytics indexes, runs `indexes-standard-20261227-04` and `indexes-standard-20261228-05v2`
(`scripts/bench_indexes.py --profile standard --reps 3 --generator gen-v2`):

| index | cells | fresh build (B) | update (C) | updates of single cells |
|---|---:|---:|---:|---|
| strong components | 10 | 1.04 | 1.16 | 1.02 (`components` insert) to 1.28 (`chain` delete: 12.2 → 15.6 µs) |
| triangles | 10 | 1.09 | 1.18 | 1.07 (`components` insert) to 1.34 (`chain` insert: 41.9 → 56.1 µs) |
| core numbers | 10 | 0.99 | 1.02 | 0.96 (`components` insert) to 1.10 (`ring` insert: 112 → 123 µs) |
| maximum flow | 10 | 1.02 | 0.87 | 0.40 (`ring` delete: 28.1 → 11.1 µs) to 1.28 (`hub` insert: 12.1 → 15.4 µs) |
| spanning forest | 10 | 1.12 | 1.04 | 0.96 (`ring` delete) to 1.13 (`hub` insert: 72.5 → 82.2 µs) |
| dominator trees | 12 | 1.04 | 1.00 | 0.91 (`chain` insert) to 1.09 (`cfg` delete: 1,458 → 1,584 µs) |

- The speedups stay what they were: B/C changed by −20% to +11% in all cells but one, `grid` deletions of
  the maximum flow, where it doubled (2,746× → 5,573×).
- Seven of the ten updates of strong components and the four small insertions into a flow take 2 to 6 µs
  more than before, those of triangles 4 to 19 µs. New in every update of these indexes are a sort of its
  changes by their IDs, so that branches which somebody has dropped long ago no longer decide what it does
  ([decision 110](decisions.md)), and the polls that let a call be [stopped](#cancellation-05). The two were
  not measured apart. Fresh builds have them, too.
- Deletions from a flow take half the time or less on `ring`, `grid` and `chain`, because an update shares
  every part of the cut's source side in which nothing changes.
- One cell changed its mode, not its time: deletions on `components` start from a flow of 0, which is solved
  from zero and now called a rebuild (100% → 4% incremental, 0.99× → 1.02×).

## Algorithm library against NetworkX (0.3)

Run `library-standard-20261221` (`scripts/bench_library.py --profile standard`). Every case runs a
function of `chronograph.algorithms` and its NetworkX counterpart on the same graph (the
snapshot converted with `chronograph.to_networkx`): seeded Barabási–Albert graphs (`ba`,
`ba-small`, `ba-match`; 4, 4 and 3 edges per new node), a seeded directed `G(n, m)` (`gnm-d`), the
DAG that orients its arcs from lower to higher node number (`dag`), a 100 × 100 grid (`grid`), and
copies with weights drawn uniformly from 1–100 (`ba-w`, `flow`, `ba-match`). Before anything is
timed, both results are compared: exactly, within the stated tolerance where floating-point sums
differ (every score on both sides must be a finite number; a NaN or infinite score is a
mismatch), or by validity and quality where the methods legitimately differ (topological orders;
Louvain with different random streams). Structural results must first be feasible on the graph:
a topological order lists every node exactly once with every arc pointing forward, a spanning
forest uses graph edges with their weights once each, closes no cycle and spans every component,
a matching uses graph edges that share no endpoint, and groups (components, communities, cliques)
are compared with their multiplicities and never list a member twice; only then are weights or
groups compared. A mismatch aborts the run, and the chronograph results of
the default and the single-thread process must be identical, for the same nonempty set of cases with
every repetition, and both must have timed the adjacency view of the same graph; otherwise no report is
written. NetworkX runs its default code paths:
`pagerank` uses SciPy, everything else in the table is pure Python. The compressed adjacency view
of every snapshot is built before timing; its one-time cost is the last line. The run below was
checked by the earlier version of these comparisons, whose tolerance check could miss a NaN score
depending on the order of the keys and whose structural checks compared only weights or sets of
groups (a repeated vertex, edge or group could pass). The [0.5 run](#algorithm-library-against-networkx-05)
uses the stricter checks.

### Run `library-standard-20261221` — profile `standard`, commit `277e3c5`

Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 hardware threads; CPython 3.13.17, chronograph 0.3.0, NetworkX 3.7 (NumPy 2.5.5, SciPy 1.18.1); seed 20261221; median of 5 repetitions per side in one process, sides alternating, garbage collector off inside timed calls; the 1-thread column is a separate process with `CHRONOGRAPH_NUM_THREADS=1` (identical results).

| algorithm | graph (n, m) | chronograph ms | 1 thread ms | NetworkX ms | NetworkX / chronograph | check |
|---|---|---:|---:|---:|---:|---|
| BFS distances from one node | `ba` (20,000, 79,984) | 2.79 | 2.78 | 17.5 | 6.3× | equal |
| Dijkstra distances from one node | `ba-w` (20,000, 79,984) | 6.63 | 7.06 | 86.7 | 13.1× | equal |
| connected components | `ba` (20,000, 79,984) | 1.15 | 1.11 | 16.6 | 14.4× | equal (1 groups) |
| strongly connected components | `gnm-d` (20,000, 80,000) | 5.04 | 4.89 | 31.9 | 6.3× | equal (761 groups) |
| topological sort | `dag` (20,000, 79,993) | 2.37 | 2.10 | 21.1 | 8.9× | valid order (orders differ) |
| PageRank (NetworkX semantics) | `gnm-d` (20,000, 80,000) | 4.42 | 4.41 | 38.1 | 8.6× | max abs diff 1.1e-19 |
| eigenvector centrality | `ba` (20,000, 79,984) | 7.38 | 7.16 | 785 | 106.3× | max abs diff 4.4e-16 |
| triangles per node | `ba` (20,000, 79,984) | 4.87 | 5.00 | 74.3 | 15.3× | equal |
| clustering coefficients | `ba` (20,000, 79,984) | 5.58 | 5.56 | 437 | 78.3× | max abs diff 0.0e+00 |
| core numbers | `ba` (20,000, 79,984) | 3.59 | 3.59 | 75.5 | 21.0× | equal |
| label propagation communities | `ba` (20,000, 79,984) | 15.7 | 15.7 | 804 | 51.2× | equal (1 groups) |
| Louvain communities (seed 1) | `ba` (20,000, 79,984) | 348 | 349 | 12,542 | 36.0× | modularity 0.3014 vs 0.3003 |
| Weisfeiler-Lehman graph hash | `ba` (20,000, 79,984) | 32.8 | 32.0 | 117 | 3.6× | equal |
| minimum spanning tree | `ba-w` (20,000, 79,984) | 7.55 | 7.62 | 134 | 17.7× | equal weight (341070) |
| maximum flow value | `flow` (20,000, 80,000) | 20.6 | 20.0 | 551 | 26.7× | equal |
| planarity test | `grid` (10,000, 19,800) | 11.0 | 11.6 | 211 | 19.2× | equal |
| betweenness centrality | `ba-small` (1,000, 3,984) | 9.93 | 75.3 | 1,514 | 152.5× (20.1× on 1 thread) | max abs diff 9.7e-17 |
| closeness centrality | `ba-small` (1,000, 3,984) | 4.30 | 22.4 | 314 | 72.9× (14.0× on 1 thread) | max abs diff 0.0e+00 |
| diameter | `ba-small` (1,000, 3,984) | 3.03 | 3.04 | 315 | 104.1× | equal |
| maximal cliques | `ba-small` (1,000, 3,984) | 1.77 | 1.70 | 5.51 | 3.1× | equal (3487 groups) |
| greedy modularity communities | `ba-small` (1,000, 3,984) | 30.9 | 30.6 | 673 | 21.8× | equal (11 groups) |
| maximum weight matching | `ba-match` (200, 591) | 1.39 | 1.29 | 41.3 | 29.8× | equal weight (6583) |

One-time compressed adjacency view on `ba` (20,000 nodes, 79,984 edges): first library call on a fresh snapshot 1.92 ms, later calls 0.13 ms (median).

Reading the table:

- All 22 results agree with NetworkX: equal (including the Weisfeiler–Lehman hash, label
  propagation, the greedy modularity partition and the maximal cliques), within `1e-9` (PageRank,
  eigenvector centrality) or `1e-12` (clustering, betweenness, closeness), or equally valid
  (topological order; Louvain modularity 0.3014 against NetworkX's 0.3003). The single-thread
  process returned bit-identical results.
- The library was 3.1–152× faster here. The gap is smallest where both sides do the same expensive
  primitive or build large outputs: maximal cliques (3.1×) return 3,487 lists, and the
  Weisfeiler–Lehman hash (3.6×) spends most of its time in BLAKE2b on both sides. For linear-time
  functions that return one entry per node (BFS, Dijkstra, components, topological sort,
  PageRank: 6.3–14×), creating the Python result — a `str` and a number per node — is a large part
  of the 1–7 ms.
- Only closeness, harmonic and betweenness centrality (and Girvan–Newman) use several threads:
  betweenness took 9.9 ms with the default cap (its 16 chunks on 20 hardware threads) and 75 ms on
  one thread (152× and 20× NetworkX). Every other row runs on the calling thread, so its two
  columns differ only by noise.
- Louvain is 36× faster than NetworkX but still the slowest row: its local moving phase, like
  NetworkX's, sweeps all nodes until none moves, and on this graph the first level needed 285
  sweeps.

## Algorithm library against NetworkX (0.5)

The same [preflight run](#release-checks-for-05) compared all 22 cases on the AMD EPYC runner
above. All passed the checks described for the [earlier comparison](#algorithm-library-against-networkx-03)
and the two thread settings gave identical Chronograph results. This does not mean the two
libraries always return identical answers: both topological orders were valid but different,
and Louvain produced modularities of 0.3018 and 0.3003. On these graphs, with the adjacency
view already built, the ratio of NetworkX time to Chronograph time ranged from 2.3 for maximal
cliques to 104.6 for eigenvector centrality. It is not a comparison with the old Windows run.

<!-- BENCH library-0.5:START -->
### Run `library-standard-20261231T055618Z` — profile `standard`, commit `c001ccc`

Linux-7.0.0-1024-azure-x86_64-with-glibc2.43, x86_64, 4 hardware threads; CPython 3.13.18, chronograph 0.5.0, NetworkX 3.7 (NumPy 2.5.5, SciPy 1.18.1); seed 20261221; median of 5 repetitions per side in one process, sides alternating, garbage collector off inside timed calls; the 1-thread column is a separate process with `CHRONOGRAPH_NUM_THREADS=1` (identical results).

| algorithm | graph (n, m) | chronograph ms | 1 thread ms | NetworkX ms | NetworkX / chronograph | check |
|---|---|---:|---:|---:|---:|---|
| BFS distances from one node | `ba` (20,000, 79,984) | 3.54 | 3.48 | 24.5 | 6.9× | equal |
| Dijkstra distances from one node | `ba-w` (20,000, 79,984) | 9.73 | 8.85 | 112 | 11.5× | equal |
| connected components | `ba` (20,000, 79,984) | 1.52 | 1.54 | 23.0 | 15.1× | equal (1 groups) |
| strongly connected components | `gnm-d` (20,000, 80,000) | 7.26 | 7.00 | 41.6 | 5.7× | equal (761 groups) |
| topological sort | `dag` (20,000, 79,993) | 4.04 | 4.13 | 28.2 | 7.0× | valid order (orders differ) |
| PageRank (NetworkX semantics) | `gnm-d` (20,000, 80,000) | 5.26 | 4.51 | 51.6 | 9.8× | max abs diff 1.1e-19 |
| eigenvector centrality | `ba` (20,000, 79,984) | 10.2 | 9.37 | 1,065 | 104.6× | max abs diff 4.4e-16 |
| triangles per node | `ba` (20,000, 79,984) | 6.56 | 5.58 | 113 | 17.3× | equal |
| clustering coefficients | `ba` (20,000, 79,984) | 7.30 | 5.81 | 506 | 69.3× | max abs diff 0.0e+00 |
| core numbers | `ba` (20,000, 79,984) | 5.53 | 3.95 | 104 | 18.8× | equal |
| label propagation communities | `ba` (20,000, 79,984) | 21.9 | 20.7 | 1,101 | 50.4× | equal (1 groups) |
| Louvain communities (seed 1) | `ba` (20,000, 79,984) | 514 | 510 | 18,327 | 35.6× | modularity 0.3018 vs 0.3003 |
| Weisfeiler-Lehman graph hash | `ba` (20,000, 79,984) | 41.6 | 39.5 | 162 | 3.9× | equal |
| minimum spanning tree | `ba-w` (20,000, 79,984) | 9.14 | 8.60 | 212 | 23.2× | equal weight (341070) |
| maximum flow value | `flow` (20,000, 80,000) | 21.8 | 21.6 | 527 | 24.2× | equal |
| planarity test | `grid` (10,000, 19,800) | 5.44 | 4.72 | 323 | 59.3× | equal |
| betweenness centrality | `ba-small` (1,000, 3,984) | 34.5 | 97.6 | 1,973 | 57.1× (20.2× on 1 thread) | max abs diff 9.7e-17 |
| closeness centrality | `ba-small` (1,000, 3,984) | 10.3 | 29.0 | 378 | 36.8× (13.0× on 1 thread) | max abs diff 0.0e+00 |
| diameter | `ba-small` (1,000, 3,984) | 4.28 | 4.19 | 389 | 90.9× | equal |
| maximal cliques | `ba-small` (1,000, 3,984) | 3.04 | 2.33 | 7.07 | 2.3× | equal (3487 groups) |
| greedy modularity communities | `ba-small` (1,000, 3,984) | 35.0 | 34.4 | 981 | 28.0× | equal (11 groups) |
| maximum weight matching | `ba-match` (200, 591) | 1.15 | 1.14 | 54.3 | 47.4× | equal weight (6583) |

One-time compressed adjacency view on `ba` (20,000 nodes, 79,984 edges): first library call on a fresh snapshot 1.60 ms, later calls 0.13 ms (median).

<!-- BENCH library-0.5:END -->

## GPU kernels (0.4)

The [GPU kernels](gpu.md) against the CPU functions they replace, best of three runs each, every
run checked against the CPU outside its timed region (`gpu_bench` example; NVIDIA GeForce GTX 1650
over Vulkan against one core of an Intel Core i7-12700K, Windows 11, release build, 2026-12-22,
other builds sharing the machine). On a random directed graph with 1,000,000 nodes and 5,000,000
arcs, with the graph already on the device:

| Kernel | CPU ms | GPU ms | Speedup |
|---|---:|---:|---:|
| BFS levels | 198.7 | 30.1 | 6.6× |
| shortest paths | 885.2 | 51.5 | 17.2× |
| weak components | 147.0 | 56.3 | 2.6× |
| PageRank, 30 iterations | 968.3 | 156.1 | 6.2× (`f32`, largest L1 difference 3.11e-7) |

Copying the adjacency to the device each time ("one-shot") took 35.1 / 78.9 / 106.0 / 176.4 ms.
On 20,000 nodes and 100,000 arcs the GPU gained little (0.98–2.3×): every round reads one word
back to test convergence. [docs/gpu.md](gpu.md#performance) has both tables, the run-to-run
variation and the command.

## Replication over HTTP (0.4)

[Replication over HTTP](semantics.md#replication-over-http) against replication between two
directories, measured in the same process by the `replication_throughput` test (a history of
1,000 small commits; server and client on the loopback of one Windows 11 machine with an
i7-12700K, release build, 2026-12-21; every object is written with a file sync, which dominates):

| Operation | Run 1 | Run 2 |
|---|---:|---:|
| push 1,000 commits to an empty server | 1.34 s | 1.32 s |
| clone 1,000 commits from the server | 1.45 s | 1.39 s |
| push the same 1,000 commits between two directories | 1.41 s | 1.35 s |
| push 1 new commit on top of them | 11.6 ms | 5.9 ms |
| pull 1 new commit | 6.0 ms | 6.1 ms |
| push with nothing new | 1.9 ms | 2.0 ms |

The first protocol sent a request per commit: in the same test, pushing 1,000 commits took 12.0 s
against 3.1 s between directories (the absolute times vary with the state of the disk; the
batched protocol measured 3.47 s against 3.32 s in an earlier run), because each request had a
connection of its own, which cost 1–4 ms on this host. The batched protocol needs a few requests per transfer, so pushing
over the loopback now costs about as much as copying between directories. (Since 0.5, 64 commits or more at once go into
[one file](#long-histories-in-packs) with one sync.)

## Long histories in packs

A history of 10,000 commits, each of which changes one attribute of one of a hundred nodes, published in three
ways: commit by commit, the same and then [packed](semantics.md#packs-for-long-histories), and all at once. Medians of five
runs of `scripts/bench_packs.py` (seconds of `publish` and `pack`: one run), commit a117f27e, on a runner of GitHub (AMD EPYC 9V74, 4 processors, Linux, run
52720219756). Every copy is compared with the original.

| | commit by commit | commit by commit, packed | at once |
|---|---:|---:|---:|
| `publish` | 10.477 s | 10.673 s | 0.125 s |
| `pack` | | 1.039 s | |
| `clone_to` | 0.508 s | 0.481 s | 0.473 s |
| `checkout` by a new handle | 0.148 s | 0.129 s | 0.125 s |
| `verify` | 0.135 s | 0.080 s | 0.075 s |
| `gc`, nothing to delete | 0.211 s | 0.081 s | 0.068 s |
| on the disk | 41.0 MB in 10,002 files | 1.8 MB in 3 files | 1.8 MB in 3 files |

- **A commit that is published alone** is a file with a sync of its own, about a millisecond here. That is what the first line measures.
- **Whoever stores 64 commits or more at once** writes a pack, with one sync: the whole history in 0.13 instead of 10.5 seconds. Every copy
  does so, too, so `clone_to` takes about the same time from files and from a pack.
- **The disk** gives each small file a block of 4 KiB, so a history takes 23 times as much room in files.
- **Reading** the files is hardly slower here, because the system has all of them in its memory. `gc` and `verify`, which look at every file,
  take two to three times as long.

## RDF interchange (0.5)

[RDF](rdf.md) documents and snapshots of a dataset generated in code (`chronograph-bench rdf`,
`crates/chronograph-bench/src/rdf.rs`): every entity has a type (100 classes), a language-tagged
label, an integer value and two links to other entities; every tenth entity has an address (a blank
node with two literal properties) and every twentieth link an annotation with two literal values.
20,000 entities are 109,000 triples. 200,000 entities are 1,090,000 triples, which give a snapshot of
442,077 nodes and 1,060,000 parallel edges (the 10,000 annotations are folded into edge attributes).

The benchmark times reading a document into quads (`parse_dataset`) and into a snapshot (`parse`),
writing that snapshot (`serialize`), and the other ways to the same snapshot: from its bytes
(`Snapshot::from_bytes`), as an import of its nodes and keyed parallel edges (`add_nodes`,
`add_parallel_edges`), and as a new release over a version without one line in a hundred
(`load_into`). Outside the timed blocks it checks that all of them give the same snapshot (content
digest `030d6cb4…` for the large one, as before) and that each written document reads back as it.

A version of a new lineage was made with the calls that edit one. It is now written in one pass over
its sorted content ([decision 100](decisions.md)), with the same handles, tries and buckets, and equal
attribute maps are one allocation. Before (commit 6007fa5) and after, on an Intel Core i7-12700K with
Windows 11, release builds, 2026-12-26: medians of 25 runs for the small dataset (5 processes of
each build in turn, 5 runs each) and of 6 for the large one (3 processes, 2 runs each). Other work
loaded the machine to 70–100 %, so the ratios say more than the times.

| 109,000 triples | Before | After | |
|---|---:|---:|---:|
| N-Triples to quads | 0.106 s | 0.079 s | not changed |
| N-Triples to a snapshot | 0.512 s | 0.151 s | 3.4× |
| Turtle to a snapshot | 0.473 s | 0.167 s | 2.8× |
| bytes to a snapshot | 0.352 s | 0.040 s | 8.8× |
| import of nodes and parallel edges | 0.146 s | 0.085 s | 1.7× |
| new release over an old one | 0.380 s | 0.232 s | 1.6× |
| heap bytes of the snapshot | 71.7 MB | 14.5 MB | 4.9× |

| 1,090,000 triples | Before | After | |
|---|---:|---:|---:|
| N-Triples (108.9 MB) to quads | 1.38 s | 1.31 s | not changed |
| Turtle (28.0 MB) to quads | 1.87 s | 1.91 s | not changed |
| N-Triples to a snapshot | 7.35 s | 2.40 s | 3.1× |
| Turtle to a snapshot | 8.64 s | 2.97 s | 2.9× |
| bytes to a snapshot | 6.69 s | 0.51 s | 13× |
| import of nodes and parallel edges | 3.40 s | 1.52 s | 2.2× |
| new release over an old one | 7.60 s | 2.75 s | 2.8× |
| snapshot to N-Triples | 2.61 s | 2.36 s | not changed |
| snapshot to Turtle | 3.27 s | 3.34 s | not changed |
| heap bytes of the snapshot | 710.9 MB | 152.5 MB | 4.7× |

Reading the syntax was a fifth of `parse` and is now half of it. The rest is numbering the terms and
sorting their node IDs, the stable labels, folding, and writing the tries and buckets; bytes have the
content in order, so they need only the last step.

Adding documents to a branch of the large snapshot (`append_into`; medians of 3 runs, 2026-12-27, the
same machine, again under load) costs what the documents hold. Every append used to read and compare
the whole workspace, which took 1.5 to 1.9 s on a similar one of 1,040,000 triples:

| Document | Time |
|---|---:|
| a person: a blank node with a name and a link from an entity | 60 ms |
| a second one, now that the workspace has an index of its blank nodes | 0.05 ms |
| a dataset of a hundredth of the size (10,900 triples) | 149 ms |
| the adverse case: all 1,090,000 triples to a workspace that has one | 8.3 s |

In the last case nearly everything is new, and `parse` reads the same document in 1.8 s.

RDFC-1.0 work depends on the structure, not the size: blank nodes that differ in their own
triples, like the 20,000 addresses here, need no Hash N-Degree Quads at all. For indistinguishable
blank nodes, `Dataset::canonicalize` with an unlimited work limit reported these
`Canonical::work()` counts (release build, same machine and conditions, raw output in
`build/rdfc-work-after.txt`):

| Input | Work units | Time |
|---|---:|---:|
| clique of 6 / 7 / 8 blank nodes | 161,406 / 1,592,815 / 17,095,912 | 0.034 / 0.47 / 3.9 s |
| collection of 100 / 300 / 1,000 identical values | 96,040 / 888,040 / 9,960,040 | 0.029 / 0.32 / 3.4 s |
| chain of 300 / 1,000 / 3,000 identical blank nodes | 804,609 / 8,982,009 / 80,946,009 | 0.29 / 3.2 / 46 s |

A unit takes 0.2–0.6 µs here, so the default limit (1,000,000 units plus 1,000 per blank node)
stops a poison dataset within about half a second; a 6-clique and a collection of 300 identical
values fit it, a 7-clique and a collection of 1,000 do not.

## SPARQL (0.5)

[SPARQL](sparql.md) queries and updates on the dataset of the RDF benchmark, built into one
snapshot (`chronograph-bench sparql`, `crates/chronograph-bench/src/sparql.rs`): 200,000
entities, 1,090,000 triples, 442,077 nodes and 1,060,000 parallel edges (100 classes; an entity
links to one entity and is related to another; one in ten has an address, one link in twenty an
annotation). Building the snapshot took 3.43 s (it was not [one pass](#rdf-interchange-05) yet). The first query that reads a predicate alone,
`SELECT (COUNT(*) AS ?n) { ?e ex:value ?v }`, took 0.182 s, of which building the snapshot's index
of edge keys is most: the same query took 0.012 s afterwards. Then every query ran five times on
the warm snapshot, and every update five times on a fresh branch of it. Intel Core i7-12700K,
Windows 11, release build, 2026-12-23, raw output in `build/sparql-bench-200k-final.json`; the
machine was otherwise idle at the start and end of the run (CPU load 5 % and 2 %), but other
sessions share it, so the numbers are indicative.

| Query | Kind | Result | Median of 5 |
|---|---|---:|---:|
| `?e a ex:Class7 ; ex:label ?l ; ex:value ?v` | star | 2,000 rows | 12.0 ms |
| `?e a ex:Class30 ; ex:address ?a . ?a ex:city ?city` | star and a blank node | 2,000 rows | 8.4 ms |
| `?a ex:linksTo ?b . ?b ex:linksTo ?c . ?c ex:related ?d` (`COUNT`) | chain | 200,000 | 774 ms |
| `?a a ex:Class1 ; ex:value ?v . ?b a ex:Class1 ; ex:value ?v FILTER(?a != ?b)` (`COUNT`) | two stars joined on a value | 398,000 | 231 ms |
| `?e a ?c ; ex:value ?v` `GROUP BY ?c` with `COUNT` and `AVG` | aggregate | 100 groups | 175 ms |
| `?r rdf:reifies ?t ; ex:source "generator" ; ex:confidence ?c` | annotations as reifier triples | 10,000 rows | 33.6 ms |
| `e:0 ex:linksTo+ ?x` (`COUNT`) | closure from a node | 5,000 | 13.1 ms |
| `e:0 (ex:linksTo\|ex:related)* ?x` (`COUNT`) | closure over two predicates | 200,000 | 573 ms |
| `?x ex:linksTo/ex:related/^ex:related e:42` | sequence to a node | 1 row | 0.01 ms |
| `?a ex:linksTo/ex:linksTo ?b` (`COUNT`) | sequence, every start | 200,000 | 396 ms |
| `ASK { e:1 (ex:linksTo\|^ex:related)+ e:12345 }` | closure between two nodes | true | 182 ms |

| Update | Quads deleted / inserted | Median of 5 |
|---|---:|---:|
| `DELETE { ?e ex:value ?v } INSERT { ?e ex:value ?w } WHERE { ?e a ex:Class7 ; ex:value ?v BIND(?v + 1 AS ?w) }` | 2,000 / 2,000 | 38.5 ms |
| `INSERT DATA` of 1,000 triples | 0 / 1,000 | 8.2 ms |
| `INSERT { ?e ex:note [ ex:text "checked" ] } WHERE { ?e a ex:Class7 }` | 0 / 4,000 | 0.22 s |
| `INSERT DATA { [] ex:text "second" }`, not the first such update of the workspace | 0 / 1 | 0.08 ms |

The last two rows were measured on 2026-12-26 (`build/sparql-bench-final2.json`), after updates with
blank nodes had been rewritten, while other builds kept the processor 30 to 100 % busy. Four runs gave
0.18 to 0.25 s and 0.06 to 0.09 ms; most other rows took 1.1 to 2 times as long as in the tables.

Patterns with a bound end read adjacency lists, so stars and chains cost 4–6 µs per solution,
and selective queries a few milliseconds. Two stars joined on a value are planned through the
value (its incoming edges) rather than through the second class, which has 2,000 members,
because triple patterns are ordered by the degree of their bound ends; a closure between two
bound nodes stops when it reaches the end. (In a development run before these two changes, on the
same machine, the join took 1.25 s for two classes without a common value and the `ASK` 0.97 s;
that run's output was not kept.) Updates edit the parallel edges they touch. The first one that
involves a blank node or an annotation also reads every node ID and edge key of the workspace, for an
index of blank nodes. That is most of the 0.22 s, and the next such update starts from that index.
Before, every update that created blank nodes derived the RDF mapping of the whole workspace again,
which cost about as much as building the snapshot: 5.61 s in the first run, and 6.5 to 7.9 s with the
load of the second.

**Stopping early** (#269). The runs above are of an engine that computed all solutions of a pattern
before it looked at `LIMIT` or `ASK`. Now an operator computes the solutions that it is asked for
([decision 95](decisions.md)). Seven queries that need a part of their solutions joined the benchmark, and
the programs with the engine before and after the change ran in turns on the same data: before, after,
after, before, and the same again, with three repetitions each time, so every number is the median of 12.
Same machine, 2026-12-27, raw output in `build/sparql-early-1-before.json` to
`build/sparql-early-8-before.json`. Other builds kept the processor 34 to 100 % busy, so both programs ran
on the performance cores with a raised priority, and the numbers are indicative.

| Query | Before | After |
|---|---:|---:|
| `SELECT ?e ?l { ?e ex:label ?l } LIMIT 10` | 31.1 ms | 0.02 ms |
| `SELECT ?a ?d { ?a ex:linksTo ?b . ?b ex:linksTo ?c . ?c ex:related ?d } LIMIT 10` | 1,118 ms | 0.03 ms |
| `SELECT DISTINCT ?c { ?e a ?c } LIMIT 5` | 41.8 ms | 0.01 ms |
| `ASK { ?a ex:linksTo ?b . ?b ex:linksTo ?c . ?c ex:related ?d }` | 1,071 ms | 0.01 ms |
| `ASK { e:0 (ex:linksTo\|ex:related)+ ?x }` | 844 ms | 0.01 ms |
| `?e ex:value 7 FILTER EXISTS { ?e ex:linksTo+ ?x }` (`COUNT`; `EXISTS` runs 200 times) | 2,979 ms | 0.62 ms |
| `?e a ex:Class7 FILTER EXISTS { ?r ex:source "generator" }` (`COUNT`; 2,000 times) | 10,026 ms | 2.66 ms |

How many quads such queries read does not depend on the machine: tests of the engine count them, ten for
`LIMIT 10` of one triple pattern, three for the `ASK` of a chain of three. The eleven queries of the first
table have nothing to stop for. They took 0.46 (annotations) to 0.93 times as long as before, since a
pattern is matched in one row that is filled and cleared instead of a table of rows for each triple
pattern. Counting the triples of a predicate, where next to nothing happens per solution but passing it
on, took longer: 22 ms instead of 17 ms (median of 4). Updates took 0.93 to 1.00 times as long.
[Stopping early](sparql.md#stopping-early) lists what still reads everything first.

At first, a step of a path was still read to its end, and so were all parallel edges between two nodes
(#544, #554). On a ring of 60,000 nodes `:e0 :next :e1 :next ...`, each with an edge `:of` to `:hub`, and on
two nodes with 2,000 parallel edges, the best of 72 runs before and after that change were:

| Query | Before | After |
|---|---:|---:|
| `SELECT ?e { :hub (^:of)+ ?e } LIMIT 1` | 5.5 ms | 0.005 ms |
| `SELECT ?x { :e0 (:next+)? ?x } LIMIT 1` | 15.9 ms | 0.004 ms |
| `ASK { :a ?p :b }` | 0.41 ms | 0.011 ms |

Complete answers did not change by more than the runs of one program differ, except for closures, which got
faster: `e:0 (ex:linksTo|ex:related)* ?x` of the first table takes 0.86 times as long.

## Standing SPARQL (0.5)

[Standing SPARQL queries](sparql.md#standing-queries), measured in
[lab run 52389265354](https://github.com/yoichiozaki/chronograph/actions/runs/52389265354)
(`47867943`, `measure.sh`, before the additional budget check within an `EXISTS` scan).
Linux x86-64 runner, AMD EPYC 7763, four logical CPUs available, Rust 1.100.1, release build.
The raw files are `lab/100000.json`, `lab/1000000.json` and `lab/runner.txt` in the
`lab-measure.sh` artifact. To repeat on a machine with room for the graph and the indexes:

```bash
cargo build --locked --release --manifest-path crates/chronograph-bench/Cargo.toml --target-dir target
target/release/chronograph-bench standing-sparql --triples 100000 --rep 5 --out small.json
target/release/chronograph-bench standing-sparql --triples 1000000 --rep 5 --out large.json
```

The generator in `crates/chronograph-bench/src/standing_sparql.rs` makes a ring of `n` entities,
five triples each. Entity `i` has `p` to `i + 1`, `q` to `i + 2` (modulo `n`), group `i mod 1000`,
value `i mod 100` and a label. A branch changes the `p` of entity `(7919 j) mod n` on step `j`
from zero: remove the link on even steps, add one to `i + 3` on odd ones. Thus one edit is
a deletion, ten and a thousand are half deletions. All versions start at the same base.

- **Chain:** two `p` steps from members of group zero. **Triangle:** count two `p` steps with
  a `q` between their ends. **Group:** count `p` by the subject's group. **Optional:** every
  `p` with the value of its object if above 40. **Not exists:** subjects with a value but no `p`.
- **Gate** is adverse by construction: every `q` is a solution as long as entity zero has a
  `p`. The first edit closes the gate. The fresh query has nothing to do; the feed has to
  report every row lost.
- The numbers are medians of five repetitions in one process after one warm-up, alternating
  which method goes first. `at` moves a dynamic index and keeps its feed, **not** the cost of
  reading all rows (`read`, measured separately). `query` parses the text and returns its
  materialized result on the same target, whose edge-key index is warm. Every answer was checked
  row for row in order outside the timers. All 36 updates stayed incremental.
- `Work` counts [maintenance units](sparql.md#what-an-update-does); `scans` is the comparable
  number of candidate triples, `at` / `query` (`Query::run_with_stats`). `KiB` is the increase in
  live requested heap bytes divided by 1,024 when retaining the first child index with its feed,
  with the base index and both snapshots already live. It is not RSS and excludes allocator overhead.

| Triples | Query | Edits | `at` ms | `query` ms | `read` ms | Work | Scans | KiB |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 100k | Chain | 1 | 0.022 | 0.028 | 0.006 | 9 | 1 / 58 | 27.3 |
| 100k | Chain | 10 | 0.133 | 0.030 | 0.006 | 45 | 1 / 58 | 162.3 |
| 100k | Chain | 1,000 | 14.064 | 0.087 | 0.025 | 4,009 | 2 / 59 | 7,657.1 |
| 100k | Triangle | 1 | 0.061 | 6.740 | 0.002 | 26 | 2 / 59,995 | 46.5 |
| 100k | Triangle | 10 | 0.367 | 7.030 | 0.002 | 155 | 25 / 59,990 | 289.8 |
| 100k | Triangle | 1,000 | 40.000 | 8.000 | 0.008 | 14,510 | 2,500 / 59,000 | 13,379.8 |
| 100k | Group | 1 | 0.049 | 7.399 | 0.795 | 17 | 1 / 39,998 | 28.7 |
| 100k | Group | 10 | 0.348 | 7.554 | 0.811 | 166 | 15 / 40,000 | 202.9 |
| 100k | Group | 1,000 | 24.608 | 8.121 | 0.815 | 16,501 | 1,500 / 40,000 | 9,468.1 |
| 100k | Optional | 1 | 0.082 | 24.450 | 11.068 | 8 | 1 / 39,998 | 18.7 |
| 100k | Optional | 10 | 0.372 | 24.476 | 10.944 | 105 | 15 / 40,000 | 160.6 |
| 100k | Optional | 1,000 | 25.684 | 25.168 | 11.025 | 10,680 | 1,500 / 40,000 | 7,843.6 |
| 100k | Not exists | 1 | 0.031 | 8.224 | 0.001 | 9 | 0 / 39,999 | 27.8 |
| 100k | Not exists | 10 | 0.212 | 8.279 | 0.002 | 80 | 5 / 39,995 | 202.4 |
| 100k | Not exists | 1,000 | 24.697 | 8.520 | 0.110 | 8,000 | 500 / 39,500 | 9,612.9 |
| 100k | Gate | 1 | 6.948 | 0.023 | 0.002 | 40,005 | 1 / 0 | 1,145.5 |
| 100k | Gate | 10 | 7.258 | 0.025 | 0.003 | 40,005 | 1 / 0 | 1,145.5 |
| 100k | Gate | 1,000 | 8.103 | 0.019 | 0.001 | 40,005 | 1 / 0 | 1,145.5 |
| 1M | Chain | 1 | 0.031 | 0.224 | 0.061 | 9 | 1 / 598 | 35.3 |
| 1M | Chain | 10 | 0.177 | 0.248 | 0.062 | 45 | 1 / 598 | 207.8 |
| 1M | Chain | 1,000 | 24.751 | 0.486 | 0.135 | 4,009 | 2 / 599 | 11,915.8 |
| 1M | Triangle | 1 | 0.101 | 74.483 | 0.003 | 26 | 2 / 599,995 | 61.1 |
| 1M | Triangle | 10 | 0.695 | 75.323 | 0.004 | 155 | 25 / 599,990 | 359.4 |
| 1M | Triangle | 1,000 | 71.579 | 76.653 | 0.009 | 14,510 | 2,500 / 599,000 | 20,709.3 |
| 1M | Group | 1 | 0.078 | 62.953 | 0.970 | 17 | 1 / 399,998 | 35.9 |
| 1M | Group | 10 | 0.679 | 62.978 | 0.992 | 166 | 15 / 400,000 | 250.7 |
| 1M | Group | 1,000 | 46.323 | 63.993 | 0.966 | 16,501 | 1,500 / 400,000 | 14,127.3 |
| 1M | Optional | 1 | 0.179 | 254.423 | 114.264 | 8 | 1 / 399,998 | 22.4 |
| 1M | Optional | 10 | 0.796 | 253.835 | 114.275 | 105 | 15 / 400,000 | 198.0 |
| 1M | Optional | 1,000 | 55.246 | 253.469 | 114.252 | 10,680 | 1,500 / 400,000 | 12,140.3 |
| 1M | Not exists | 1 | 0.036 | 87.436 | 0.001 | 9 | 0 / 399,999 | 34.2 |
| 1M | Not exists | 10 | 0.307 | 87.290 | 0.004 | 80 | 5 / 399,995 | 256.8 |
| 1M | Not exists | 1,000 | 46.549 | 90.383 | 0.216 | 8,000 | 500 / 399,500 | 15,307.0 |
| 1M | Gate | 1 | 90.153 | 0.104 | 0.033 | 400,005 | 1 / 0 | 10,357.7 |
| 1M | Gate | 10 | 90.845 | 0.102 | 0.034 | 400,005 | 1 / 0 | 10,357.7 |
| 1M | Gate | 1,000 | 93.050 | 0.112 | 0.035 | 400,005 | 1 / 0 | 10,357.7 |

For the five regular queries, scaling the data by ten did not increase the counted work at
any of the three edit sizes. The trees grew and updates still took longer. The first index
was expensive: 0.085–0.280 s and 21.7–62.7 MiB at 100k; 1.003–3.787 s and 219.9–632.7 MiB at
1M. The selective chain illustrates when **not** to build one: a warm fresh query finds very
few rows, while the index must keep the links it may need later. With 1,000 edits at 100k,
none of the five indexes beat a warm `query`. At 1M four did, but reading all 200,000 rows
of the optional join took another 114 ms. Reading just the change feed is a different workload.

## Incremental Datalog (0.5)

[Datalog](datalog.md) indexes on two classic recursive programs, transitive closure
(`tc(X, Y) :- edge(X, Y). tc(X, Z) :- tc(X, Y), edge(Y, Z).`) on a random DAG (every node has 2
arcs to nodes at most 12 positions ahead, so a node reaches most later nodes) and same generation
(`sg(X, Y) :- edge(P, X), edge(P, Y), X != Y. sg(X, Y) :- edge(A, X), sg(A, B), edge(B, Y).`) on
a random tree (the parent of node `i` is one of the 40 nodes before it). For batches of 1, 10 and
100 random arc insertions (forward arcs within the same span) or deletions, each applied to 5
sibling branches of one base version, the `datalog_updates` example times `Datalog::at` from the
base index (dynamic policy) and a fresh `Datalog::build_with` on the same target, and checks
outside the timed sections that both hold the same relation. Medians over the 5 scenarios; the
ratio is the fresh time divided by the update time; *changed* is the number of facts gained or
lost; *overdeleted* (facts deleted before rederivation) and *copied* (tree nodes copied or
allocated) describe the updates that stayed incremental; *work* is the update's work units,
including the rebuild when it fell back to one. Windows 11, Intel Core i7-12700K, release build,
2026-12-27; other builds were running on the machine, so the times are indicative.

Transitive closure, 2,000 nodes, 3,817 arcs, 1,622,240 facts; fresh build 2,267.9 ms, 4,710,579
work units:

| Batch | Fresh ms | Update ms | Ratio | Incremental | Changed | Overdeleted | Copied | Work |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| insert 1 | 2,286.2 | 0.088 | 25,833× | 5/5 | 6 | 0 | 31 | 18 |
| insert 10 | 2,313.7 | 15.010 | 154× | 5/5 | 2,188 | 0 | 4,463 | 14,440 |
| insert 100 | 2,348.5 | 123.1 | 19.1× | 5/5 | 26,889 | 0 | 24,188 | 157,184 |
| delete 1 | 2,261.0 | 7.777 | 291× | 5/5 | 11 | 558 | 947 | 10,481 |
| delete 10 | 2,261.8 | 100.3 | 22.5× | 4/5 | 2,219 | 9,789 | 10,967 | 143,410 |
| delete 100 | 2,217.5 | 3,044.5 | 0.7× | 2/5 | 35,015 | 257,971 | 72,292 | 5,643,303 |

Same generation, 6,000 nodes, 5,999 arcs, 125,582 facts; fresh build 143.1 ms, 398,010 work
units:

| Batch | Fresh ms | Update ms | Ratio | Incremental | Changed | Overdeleted | Copied | Work |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| insert 1 | 142.3 | 0.619 | 230× | 5/5 | 286 | 0 | 166 | 864 |
| insert 10 | 141.9 | 6.592 | 21.5× | 5/5 | 3,952 | 0 | 1,631 | 12,168 |
| insert 100 | 1,579.9 | 1,736.2 | 0.9× | 5/5 | 1,135,872 | 0 | 62,695 | 3,470,769 |
| delete 1 | 141.6 | 0.256 | 552× | 5/5 | 46 | 46 | 84 | 266 |
| delete 10 | 124.0 | 59.859 | 2.1× | 4/5 | 14,114 | 14,114 | 2,689 | 125,752 |
| delete 100 | 77.2 | 135.7 | 0.6× | 0/5 | 56,074 | – | – | 326,077 |

- Small batches are two to four orders of magnitude cheaper than a fresh evaluation, deletions
  included: a deleted fact is rechecked in rank order and kept when a derivation from lower
  ranks remains, so deleting one arc of the closure deleted a median of 558 facts. Before this
  check, with plain DRed overdeletion, deleting one arc of the 400-node closure of the quick run
  (60,406 facts) overdeleted 16,010 facts on average before exhausting its budget, and the
  update rebuilt, 0.7 times as fast as a fresh evaluation; with the check it deleted 21 facts and
  ran 147 times faster (`build/datalog-bench-quick-plain-dred.txt` and
  `build/datalog-bench-quick.txt`, from `cargo run --release -p chronograph-core --example
  datalog_updates -- --quick`).
- The adverse cases are batches that change a large part of the result. Inserting 100 arcs into
  the tree multiplies the same-generation relation by ten. The update goes on, since a fresh
  evaluation derives the new facts as well, and takes a little longer (0.9×). Deleting 100 arcs of the
  closure makes most facts lose their shortest derivations, which deletes and rederives far more
  facts than change, and deleting 100 arcs of the tree removes 45% of the same-generation facts.
  Most of these updates [give up](#when-an-update-gives-up-05) after a part of that and rebuild. They
  ran at 0.7 and 0.6 times the speed of a fresh evaluation of their target in both of two runs. With half
  the work of the base's evaluation as a budget, as updates had it before, it was 0.5 to 0.6 and 0.4
  times (two runs, in turn with these).
- Updates copy the tree nodes on the paths of the facts they write (changed, overdeleted and
  rederived facts), from 31 nodes for one inserted arc of the closure to 72,292 when deleting 100
  arcs rewrote much of it; every other node stays shared with the base version, and sibling
  branches never copy each other's nodes.

## Ontology reasoning, alignment and repair (0.5)

The `ontology_bench` example measures the [ontology toolkit](ontology.md) on generated
ontologies (`cargo run --release --locked -p chronograph-core --example ontology_bench`; raw
output in `build/ontology-bench.txt`, and `build/ontology-bench-quick.txt` for `-- --quick`).
Windows 11, Intel Core i7-12700K, release build, 2026-12-23; other builds were running on the
machine, so the times are indicative.

**Reasoning.** A random ontology of 2,000 named classes (each under a random earlier class), a
disjointness axiom for every tenth class, 200 object properties with domains and ranges, and
10,000 individuals with one type and one link each: 24,798 asserted triples. For batches of 1 to
1,000 random edits (insertions of type assertions and subclass links, half each, or
deletions of asserted ones), each on 5 sibling branches of the base version, the example times
`Reasoner::at` from the base reasoner (dynamic policy) and a fresh `Reasoner::build_with` on the
same target, and checks outside the timed sections that both give the same triples,
unsatisfiable classes and inconsistencies. Medians over the 5 scenarios; the ratio is the fresh
time divided by the update time; *changed* is the number of entailed triples gained or lost;
*work* is the update's work units, including the rebuild when it fell back to one.

RDFS (2026-12-27, like the next table): a fresh reasoner took 1,249.1 ms (median of 3) for 251,574
triples (226,776 inferred) and 2,187,406 work units; `materialize` took 1,043.6 ms.

| Batch | Fresh ms | Update ms | Ratio | Incremental | Changed | Work |
|---|---:|---:|---:|---:|---:|---:|
| insert 1 | 1,306.7 | 0.156 | 8,376× | 5/5 | 4 | 43 |
| insert 10 | 1,271.2 | 9.007 | 141× | 5/5 | 1,210 | 11,088 |
| insert 100 | 1,323.0 | 108.2 | 12.2× | 5/5 | 13,618 | 169,399 |
| insert 1,000 | 2,844.6 | 1,459.7 | 1.9× | 5/5 | 171,460 | 2,709,750 |
| delete 1 | 1,283.5 | 0.701 | 1,831× | 5/5 | 6 | 1,885 |
| delete 10 | 1,341.0 | 49.387 | 27.2× | 5/5 | 377 | 233,755 |
| delete 100 | 1,172.4 | 579.0 | 2.0× | 5/5 | 4,933 | 3,006,260 |
| delete 1,000 | 748.2 | 938.6 | 0.8× | 0/5 | 58,269 | 1,586,573 |

OWL 2 RL: a fresh reasoner took 3,696.1 ms for 273,192 triples (248,394 inferred), 298
unsatisfiable classes and 5,322 inconsistencies (random disjointness axioms against a random
taxonomy and random types) and 4,382,244 work units; `materialize` took 1,185.2 ms.

| Batch | Fresh ms | Update ms | Ratio | Incremental | Changed | Work |
|---|---:|---:|---:|---:|---:|---:|
| insert 1 | 3,931.0 | 0.408 | 9,642× | 5/5 | 4 | 68 |
| insert 10 | 3,825.9 | 31.390 | 122× | 5/5 | 1,232 | 20,654 |
| insert 100 | 4,279.8 | 338.5 | 12.6× | 5/5 | 13,863 | 282,502 |
| insert 1,000 | 8,227.0 | 5,386.9 | 1.5× | 5/5 | 174,575 | 4,121,240 |
| delete 1 | 3,839.9 | 1.921 | 1,999× | 5/5 | 6 | 4,260 |
| delete 10 | 3,350.4 | 95.612 | 35.0× | 5/5 | 385 | 445,274 |
| delete 100 | 3,888.7 | 1,556.6 | 2.5× | 5/5 | 5,029 | 5,507,682 |
| delete 1,000 | 2,792.5 | 2,938.2 | 1.0× | 0/5 | 59,339 | 3,572,492 |

- Single edits are three to four orders of magnitude cheaper than a fresh reasoner, deletions
  included. Inserted subclass links change the most: a link under a class high in the
  taxonomy types every individual below it again, hence 1,210 changed triples for 10 edits.
- Large batches pay off unless they undo much of the closure. 1,000 insertions change 171,460 and 174,575
  triples and run at 1.9 to 2.1 (RDFS) and 1.5 to 1.8 times (OWL 2 RL) the speed of a fresh reasoner in two
  runs; 100 deletions, among them subclass links that hold up much of the closure, at 2.0 to 2.2 and 2.5 to
  2.6 times. After 1,000 deletions the updates [give up](#when-an-update-gives-up-05) and rebuild, at 0.8 and
  0.9 to 1.0 times. While updates had half the work of the last full evaluation as a budget, all three rebuilt
  after they had spent it: at 0.7 to 0.8 times the speed after the insertions, 0.8 to 0.9 after the 100
  deletions and 0.6 to 0.8 after the 1,000 (two runs, in turn with these).

**Alignment.** `generate_pair` pairs of 60 classes for the 20 seeds 100–119 (the matchers were
tuned on seeds 0–4), at four levels of label noise with the other options at their defaults,
aligned with and without the structural matchers. Means of precision, recall and F1 against the
reference alignment, mean numbers of correspondences found and in the reference, and the median
time of `align`:

| Label noise | Matchers | Precision | Recall | F1 | Found | Reference | ms |
|---:|---|---:|---:|---:|---:|---:|---:|
| 0.0 | lexical | 0.972 | 0.988 | 0.980 | 62 | 61 | 1.81 |
| 0.0 | lexical + structural | 1.000 | 1.000 | 1.000 | 61 | 61 | 2.37 |
| 0.2 | lexical | 0.945 | 0.917 | 0.930 | 59 | 61 | 1.72 |
| 0.2 | lexical + structural | 0.989 | 0.925 | 0.956 | 57 | 61 | 2.17 |
| 0.4 | lexical | 0.902 | 0.818 | 0.858 | 55 | 61 | 1.75 |
| 0.4 | lexical + structural | 0.978 | 0.812 | 0.887 | 50 | 61 | 2.17 |
| 0.6 | lexical | 0.847 | 0.740 | 0.789 | 53 | 61 | 1.61 |
| 0.6 | lexical + structural | 0.957 | 0.735 | 0.831 | 47 | 61 | 1.99 |

Larger pairs (seed 100, label noise 0.3): 250 classes per ontology (495 in both) aligned in
14.0 ms with F1 0.924, and 1,000 (1,989 in both) in 81.6 ms with F1 0.918.

**Alignment on public data.** Generated pairs show whether the matchers do what they are meant to, not
how they fare on ontologies that people wrote. `scripts/alignment_eval.py` downloads two tracks of the
[Ontology Alignment Evaluation Initiative](https://oaei.ontologymatching.org/) (the data have no license
to redistribute them, so they are not in the repository) and scores `align` at its default threshold,
which was not tuned on them. *Anatomy* aligns 2,744 classes of the mouse anatomy with 3,304 classes of
the human anatomy; *Conference* is 21 pairs of small ontologies about conferences, with the public
reference `ra1`. 2026-12-26, on the machine above (a run of 2026-12-27, which read nothing but the archives
whose SHA-256 its report names, gave the same precision, recall and counts):

| Track | Matchers | Precision | Recall | F1 | Found | Right | Reference | Seconds |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Anatomy | names | 0.753 | 0.888 | 0.815 | 1,788 | 1,346 | 1,516 | 3.43 |
| Anatomy | names and structure | 0.971 | 0.766 | 0.857 | 1,197 | 1,162 | 1,516 | 3.73 |
| Anatomy | … repaired, exact where it can be | 0.972 | 0.766 | 0.857 | 1,195 | 1,162 | 1,516 | +23.96 |
| Conference | names | 0.481 | 0.675 | 0.562 | 428 | 206 | 305 | 0.09 |
| Conference | names and structure | 0.751 | 0.584 | 0.657 | 237 | 178 | 305 | 0.10 |
| Conference | … repaired, exact where it can be | 0.761 | 0.584 | 0.660 | 234 | 178 | 305 | +2.04 |

- For comparison, the [2023 campaign](https://oaei.ontologymatching.org/2023/results/anatomy/index.html)
  reports F1 values from 0.76 to 0.94 on Anatomy: 0.766 for equal strings, 0.828 for LogMapLite, 0.881
  for LogMap and 0.941 for Matcha. Those above 0.88 use background knowledge (other ontologies, or
  language models), which `align` does not. The campaign's figures for Conference use another reference
  (`rar2-M3`), so they are not comparable one to one; there equal strings reach 0.53 and LogMap 0.64.
- The structural matchers trade recall for precision. On Anatomy a threshold of 0.5 would have given
  F1 0.893; the default stays, because a wrong correspondence costs a curator more than a missing one.
- Reading synonyms that are nodes (5,264 in the human anatomy) is worth 0.045 of F1 on Anatomy.
- The alignments make 188 and 22 classes unsatisfiable. The repair removes 2 and 3 correspondences,
  and none of them is right by the reference.

**Repair.** The same 60-class pairs at label noise 0.4: the alignment found plus three wrong
correspondences between random classes (confidence 0.6–0.9), repaired greedily and exactly. In
all, the 20 alignments made 127 classes unsatisfiable through 60 conflicts (a median of 0 per
pair). The exact repair removed 10 correspondences (confidence 8.375) and the greedy one 28
(25.683): the exact repair lost less on 3 pairs and the same on 17. By the reference, all 10
correspondences the exact repair removed were wrong: 6 of the 60 added ones, and 4 that the
matchers found with confidence 1 between classes whose perturbed labels had become equal. The
greedy repair kept those 4 (confidence 1 comes first) and removed 21 right correspondences
that contradict them, on 3 pairs (`build/ontology-bench-repairs.txt`, from `-- --repairs`, which
prints every pair's removals). The exact repair raised the mean precision from 0.924 to 0.932
(F1 0.864 to 0.867): wrong correspondences that make no class unsatisfiable stay. Median times:
35.0 ms greedy, 43.3 ms exact. The example checks that no class the ontologies leave
satisfiable is unsatisfiable after either repair.

## SHACL validation (0.5)

[SHACL](shacl.md) validators on a generated people-and-organizations dataset
(`crates/chronograph-core/examples/shacl_updates.rs`): 20,000 people and 50 organizations, 131,364
triples and 59,794 nodes, validated against four shapes — people (a class target that includes
the subclass `ex:Employee`) need one string name, a well-formed email (`sh:pattern`), an integer
age in range and acquaintances that are people with an email (`sh:class`, `sh:node`); employees
work for exactly one organization that has a name (a sequence path); organizations need a name
and an employee (an inverse path). Every fortieth email is malformed, every fiftieth person has
no name and every fourth person knows person 0, so the base version has 1,107 results over 26,717
focus nodes; a fresh validation takes 210.4 ms (median of 3) and 1,119,497 work units. For
batches of 1 to 10,000 random triple insertions (acquaintances, second emails, names and ages,
new people) or deletions (any triple but the subclass axiom), each applied to 5 sibling branches
of the base version, and for three single-triple deletions that reach further, the example times
`Validator::at` from the base validator under the dynamic and the conservative policy and a fresh
`Validator::build_with` on the same target, and checks outside the timed sections that both
updates give the fresh validation's results. Medians over the scenarios; the ratio is the fresh
time divided by the dynamic update's time; *affected* counts the (shape, focus node) pairs
validated again, *results* the results gained or lost, *copied* the result-tree nodes the update
wrote and *work* the dynamic update's work units. Windows 11, Intel Core i7-12700K, release
build, 2026-12-27; other builds were running on the machine, so the times are indicative.

| Change | Fresh ms | Update ms (dynamic) | Ratio | Incremental | Conservative ms | Affected | Results | Copied | Work |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| insert 1 | 216.2 | 0.049 | 4,431× | 5/5 | 0.015 (5/5) | 1 | 0 | 0 | 88 |
| insert 10 | 210.8 | 0.249 | 848× | 5/5 | 0.181 (5/5) | 20 | 4 | 5 | 1,030 |
| insert 100 | 210.3 | 1.929 | 109× | 5/5 | 1.889 (5/5) | 196 | 48 | 30 | 10,071 |
| insert 1,000 | 214.3 | 19.507 | 11.0× | 5/5 | 19.281 (5/5) | 1,956 | 451 | 63 | 94,275 |
| insert 10,000 | 241.3 | 167.634 | 1.4× | 5/5 | 164.190 (5/5) | 16,956 | 4,595 | 207 | 726,534 |
| delete 1 | 207.7 | 0.051 | 4,072× | 5/5 | 206.5 (rebuilds) | 1 | 0 | 0 | 72 |
| delete 10 | 206.3 | 0.374 | 552× | 5/5 | 206.0 (rebuilds) | 23 | 12 | 11 | 1,346 |
| delete 100 | 205.2 | 2.507 | 81.8× | 5/5 | 205.4 (rebuilds) | 230 | 104 | 47 | 11,169 |
| delete 1,000 | 206.8 | 21.062 | 9.8× | 5/5 | 207.9 (rebuilds) | 2,061 | 860 | 61 | 98,299 |
| delete 10,000 | 189.0 | 154.230 | 1.2× | 5/5 | 209.4 (rebuilds) | 17,082 | 8,650 | 301 | 681,953 |
| an organization's name | 205.1 | 0.699 | 293× | 5/5 | 204.9 (rebuilds) | 137 | 136 | 7 | 4,758 |
| person 0's email | 208.2 | 66.945 | 3.1× | 1/1 | 208.7 (rebuilds) | 5,003 | 5,002 | 229 | 380,982 |
| the subclass axiom | 152.0 | 159.160 (rebuild) | 1.0× | 0/1 | 163.7 (rebuilds) | – | 12,535 | – | 844,454 |

- Small changes cost what they touch: one triple is validated again from the one or two focus
  nodes that read it, three to four orders of magnitude faster than a fresh validation, and a
  batch of 100 validates about two hundred (shape, focus node) pairs again, a hundred times
  faster. Batches of 10,000 changes, one for every 13 triples, reach two thirds of the focus nodes and are
  still 1.3 to 1.4 times (insertions) and 1.0 to 1.4 times (deletions) as fast in five runs. While
  validating the affected focus nodes [had a budget](#when-an-update-gives-up-05), they ran at 0.6 to 0.7
  times the speed (two runs, in turn with two of these).
- The conservative policy rebuilds on every deletion of a triple the shapes read, which here is
  any triple, so its deletions cost a fresh validation; insertions are incremental under both
  policies.
- Removing an organization's name reaches its employees through the sequence path
  `( ex:worksFor ex:name )`: the organization and its employees make 137 pairs. Removing the
  email of person 0, whom about 5,000 people know, makes each of them fail
  `sh:node ex:ContactShape`: 5,003 pairs validated again, 3.0 to 3.1 times faster than a fresh
  validation. Removing the axiom `ex:Employee rdfs:subClassOf ex:Person` changes the class target of
  every employee, so the update rebuilds at once with the reason; the attempt costs nothing measurable
  (1.0 to 1.1×).

## When an update gives up (0.5)

An update of a Datalog index, and so of a reasoner, stopped when its work reached half the work of the
last full evaluation. It now [estimates what the losses of the new version will still
cost](datalog.md#when-an-update-gives-up), and stops when that is more than a full evaluation
([decision 100](decisions.md), #269).

**Both rules in turn.** The engine of commit 83022604 and that of this change ran as they are, and with a
switch, patched into a copy, that keeps updates from stopping: twenty programs, batches of 1 to 10,000
random insertions, deletions or half of each (at most two thirds of the arcs), and three versions for each
batch. The base index followed every version (dynamic policy); the update that never stops and a fresh
evaluation gave the times to beat. The engines took turns (before, after, after, before) with two
repetitions each time. A time is the best of an engine's four, a ratio has both of its times from the same
engine, and all three ways gave the same facts. Intel Core i7-12700K, Windows 11, release builds without
LTO, 2026-12-27; five programs ran at the same time, beside other work on the machine. The harness and its
raw output are under the ignored `build/grid/`.

**Graphs that the rule was not made for.** The rule and its weights are the best of more than two hundred
variants that were simulated on the first ten programs, with other graphs and batches. A choice looks
better where it was made: the loss that the next table gives was 1.07 there. So a first comparison had new
graphs and five more programs (*pairs* to *loads*), and found a mistake. In *pairs*, whose facts have many
derivations, batches with 3 to 10 deletions rebuilt, although the update would have been 2.5 to 5.3 times
as fast. The rule was changed for that. The numbers here are of graphs and batches that were drawn after
the change, and the last five programs were written after it.

The 602 updates that take at least a tenth of a fresh evaluation if they never stop, against the better of
the two ways (geometric means of the ratios, 1.00 would be the right choice every time without any cost),
and all updates that a rule gave up although they were faster than a fresh evaluation:

| Programs | Updates | Loss before | Loss after | Given up although faster |
|---|---:|---:|---:|---:|
| the ten of the choice, other graphs | 299 | 1.36 | 1.09 | 41 → 2 |
| the five of the first comparison, other graphs | 150 | 1.65 | 1.14 | 19 → 3 |
| five that were written after the change | 153 | 1.53 | 1.16 | 26 → 3 |
| all twenty | 602 | 1.47 | 1.12 | 86 → 8 |

- **Insertions are followed.** 43 of the 86 updates that the old rule gave up although they were faster only
  inserted, and a fresh evaluation has the work for what is new as well. None of the 8 that are left did. Of
  these, 4 would have been faster by more than a tenth: they would have run at 1.2 to 1.9 times the speed
  of a fresh evaluation, and ran at 0.65 to 0.88 times.
- **Deletions that undo most of a result are given up earlier.** The attempt before a rebuild cost 0.14
  evaluations of the base in the median, and 0.68 before.
- **Not every update gained.** Of the 602, 257 are faster than before by more than a tenth, and 28 are slower
  by more than a tenth. The worst are two of the three mixed batches of 300 on *bounded*: the old rule
  followed them at 1.5 and 1.6 times the speed, and the new one gives up and reaches 0.83. Insertions that
  multiply a relation, as in *sg/tree*, are followed at 0.8 to 0.9 times the speed, where the old rule
  rebuilt soon and reached 0.97: a new fact costs an update somewhat more than a fresh evaluation.
- **What no estimate avoids.** An update has to see some of its losses before it knows. Half of the arcs of the
  DAG hold up all but 2% of its closure. Without them a fresh evaluation takes 5 ms and `at` 50 ms, a tenth of
  the evaluation of the base (it took 0.4 s before). Without recursion the changed facts themselves are most of
  the work: batches of 10,000 on *hops*, *triangles* and *aggregates*, a seventh to four ninths of the arcs,
  run at 0.5 to 1.0 times the speed.
- **Larger relations** behave alike. For 32 batches of deletions on a closure of 1.6 million facts, on 123,460
  same-generation facts and on the RDFS closure of 2,000 classes, the loss fell from 1.68 to 1.19.
- **Indexes that began empty** decide alike. All of the above starts from an index that was built on its
  version. Seven others followed a graph from nothing in batches of 20 arcs. Of 47 batches of 1 to 1,000
  deletions on the grown versions, 44 went the way that they went from an index built there, and three
  another one (the ranks of the facts differ, since they follow the order in which the facts came). This
  takes what indexes [learn from their growth](datalog.md#when-an-update-gives-up). Without it, 9 of the
  updates that are followed rebuilt, for example after the deletion of one arc in *pairs* (642 ms instead
  of 9.5) and of 100 triples in *rdfs* (275 ms instead of 63). A validator that had grown from nothing to
  8,000 people followed 1,000 new names in 8.7 ms, where it had rebuilt in 27 (best of three runs with
  three to five repetitions each).
- **What came after the comparison.** Indexes did not learn in it yet, and what an update [reads in
  vain](datalog.md#when-an-update-gives-up) had no bound. All 1,290 updates were run again with both, on an
  engine whose OWL 2 RL rules had grown. 1,286 took the same way with the same work, and the other four, of
  *owl-rl*, rebuild as before. The bound stopped none of them. Batches of 1 to 30 changes take as long as
  without both (264 updates of eight programs, 6 rounds in turn: 1.00 times). Since then the bounds hold
  [within one change](datalog.md#when-an-update-gives-up), too (#555). That changed neither the way nor the
  work nor the reason of any of the 1,290 updates. In cycles of the processor, both engines in turn, fresh
  evaluations take 1.00 times as long (nine programs, 10 rounds), and so do updates of 1 to 300 changes (340
  updates of ten programs, 8 rounds).
- **Small batches cost what they did.** Batches of 1 and 3 on seven programs (105 updates, 8 rounds of both
  engines in turn) took 0.98 times as long as before by their best times and 1.01 times by the medians of the
  rounds. For 1 to 10 deletions on eleven recursive programs (99 updates, 4 rounds) it was 0.99 and 1.00.
  Single programs differed by up to a quarter in either direction, and not the same way in another run.

| Program | On | Facts | Fresh evaluation |
|---|---|---:|---:|
| tc/dag | transitive closure; 1,000 nodes with 2 arcs each to one of the next 12 | 407,592 | 516 ms |
| tc/tree | transitive closure; a tree of 12,000 nodes, each below a random earlier one | 103,612 | 106 ms |
| tc/cyclic | transitive closure; 300 nodes, 900 random arcs | 80,943 | 113 ms |
| sg/tree | same generation; a tree of 4,000 nodes, each below one of the 40 before it | 76,140 | 85 ms |
| reach | the nodes reachable from one; 40,000 nodes, 80,000 random arcs | 31,988 | 83 ms |
| rdfs | the reasoner's RDFS rules; 500 classes, 4,000 individuals | 76,140 | 261 ms |
| owl-rl | the reasoner's OWL 2 RL rules; the same ontology | 84,517 | 963 ms |
| hops | paths of two arcs; 12,000 nodes, 48,000 random arcs | 192,378 | 79 ms |
| triangles | triangles; 900 nodes, 22,500 random arcs | 15,303 | 117 ms |
| aggregates | degrees, hubs by degree, and their neighbors that are none; 12,000 nodes, 72,000 random arcs | 60,389 | 66 ms |
| pairs | transitive closure by pairs of paths; 250 nodes with 2 arcs each to one of the next 12 | 23,334 | 331 ms |
| parity | paths of an odd and of an even length, by mutual recursion; 500 nodes, arcs as before | 186,247 | 206 ms |
| roots | the nodes reachable from those that no arc enters; 4,000 nodes, 4,000 random arcs | 31,165 | 32 ms |
| squares | cycles of four arcs; 500 nodes, 6,000 random arcs | 19,518 | 154 ms |
| loads | arcs between nodes with a large sum of weights; 8,000 nodes, 48,000 random arcs | 36,415 | 69 ms |
| bounded | paths of up to five arcs with their length; 3,000 nodes, 6,000 random arcs | 178,485 | 215 ms |
| mutual | pairs of nodes that reach each other, over a closure; 300 nodes, 600 random arcs | 89,732 | 88 ms |
| filtered | a closure over the arcs of nodes with at most two; 2,000 nodes, 3,000 random arcs | 15,470 | 12 ms |
| cocited | pairs of nodes with a common predecessor; 6,000 nodes, 48,000 random arcs | 190,869 | 139 ms |
| connected | connected components as pairs of nodes; 600 nodes, 450 random arcs | 128,886 | 176 ms |

How many times as fast as a fresh evaluation `at` was, before → after, and in brackets the update that never
stops (medians of the three versions; – where it had taken more than five times as long as a fresh
evaluation on a smaller batch, and was not tried):

| Program | Batch | 10 | 30 | 100 | 300 | 1,000 | 3,000 | 10,000 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| tc/dag | insert | 89 → 87 (89) | 30 → 30 (30) | 12 → 12 (12) | 5.9 → 5.7 (5.9) | 0.77 → 2.6 (2.7) |  |  |
| tc/dag | delete | 1.7 → 1.8 (1.8) | 0.54 → 0.67 (0.46) | 0.54 → 0.80 (0.31) | 0.49 → 0.91 (0.18) | 0.01 → 0.11 (–) |  |  |
| tc/dag | mixed | 44 → 42 (44) | 0.57 → 1.1 (1.1) | 0.55 → 0.67 (0.55) | 0.55 → 0.85 (0.25) | 0.54 → 0.92 (0.19) |  |  |
| tc/tree | insert | 49 → 52 (51) | 61 → 62 (63) | 16 → 16 (18) | 6.6 → 6.4 (6.8) | 2.4 → 2.3 (2.3) | 0.78 → 1.2 (1.2) |  |
| tc/tree | delete | 72 → 52 (55) | 35 → 33 (34) | 8.1 → 7.9 (7.9) | 1.3 → 1.3 (1.4) | 0.36 → 0.88 (0.48) | 0.21 → 0.72 (0.12) |  |
| tc/tree | mixed | 68 → 61 (61) | 60 → 65 (59) | 9.2 → 9.9 (8.6) | 3.6 → 3.5 (3.4) | 1.0 → 0.74 (1.0) | 0.44 → 0.84 (0.43) |  |
| tc/cyclic | insert | 70 → 70 (72) | 28 → 30 (31) | 8.2 → 7.9 (8.0) | 3.9 → 4.0 (3.9) |  |  |  |
| tc/cyclic | delete | 3.7 → 3.6 (3.8) | 0.59 → 1.2 (1.2) | 0.54 → 0.92 (0.40) | 0.41 → 0.91 (0.16) |  |  |  |
| tc/cyclic | mixed | 7.5 → 7.9 (7.9) | 2.1 → 2.1 (2.1) | 0.60 → 0.82 (0.70) | 0.57 → 0.92 (0.35) |  |  |  |
| sg/tree | insert | 0.77 → 1.7 (1.7) | 6.2 → 6.2 (6.1) | 0.96 → 0.87 (0.89) | 0.98 → 0.85 (0.83) | 0.97 → 0.81 (0.79) |  |  |
| sg/tree | delete | 5.2 → 5.6 (5.1) | 1.7 → 1.6 (1.7) | 0.41 → 0.60 (0.39) | 0.22 → 0.60 (0.07) | 0.10 → 0.42 (–) |  |  |
| sg/tree | mixed | 18 → 18 (18) | 4.2 → 4.1 (4.1) | 0.72 → 0.79 (0.77) | 0.66 → 0.88 (0.41) | 0.61 → 0.92 (0.24) |  |  |
| reach | insert | 1138 → 1076 (1244) | 276 → 264 (422) | 97 → 96 (127) | 37 → 37 (38) | 14 → 13 (12) | 5.2 → 5.3 (5.2) | 2.0 → 2.0 (2.0) |
| reach | delete | 360 → 394 (530) | 47 → 42 (45) | 34 → 33 (34) | 13 → 12 (12) | 2.8 → 2.8 (2.8) | 1.2 → 1.2 (1.2) | 0.41 → 0.86 (0.39) |
| reach | mixed | 719 → 692 (923) | 138 → 130 (160) | 56 → 53 (59) | 22 → 21 (21) | 4.1 → 4.1 (4.2) | 2.1 → 2.0 (2.1) | 0.45 → 0.66 (0.48) |
| rdfs | insert | 47 → 46 (45) | 19 → 18 (19) | 6.0 → 6.1 (6.3) | 0.75 → 2.1 (2.1) | 0.92 → 1.2 (1.2) |  |  |
| rdfs | delete | 31 → 30 (30) | 8.4 → 8.9 (8.7) | 0.76 → 2.1 (2.1) | 0.70 → 0.89 (0.44) | 0.49 → 0.94 (0.16) |  |  |
| rdfs | mixed | 88 → 89 (90) | 12 → 12 (12) | 0.78 → 2.2 (2.1) | 0.82 → 1.1 (1.1) | 0.87 → 0.92 (0.56) |  |  |
| owl-rl | insert | 40 → 37 (40) | 17 → 15 (17) | 5.2 → 4.4 (4.9) | 0.79 → 1.4 (1.4) |  |  |  |
| owl-rl | delete | 40 → 42 (43) | 10 → 9.9 (10) | 0.81 → 2.6 (2.6) | 0.77 → 0.89 (0.61) |  |  |  |
| owl-rl | mixed | 106 → 102 (105) | 13 → 13 (13) | 0.82 → 2.6 (2.7) | 0.85 → 1.2 (1.2) |  |  |  |
| hops | insert | 344 → 312 (468) | 117 → 115 (136) | 36 → 37 (38) | 15 → 16 (15) | 5.7 → 5.8 (5.7) | 2.4 → 2.4 (2.4) | 0.94 → 0.95 (0.94) |
| hops | delete | 417 → 427 (580) | 151 → 151 (192) | 48 → 48 (50) | 19 → 18 (19) | 6.3 → 6.2 (6.5) | 2.2 → 2.2 (2.2) | 0.55 → 0.88 (0.57) |
| hops | mixed | 345 → 395 (454) | 132 → 122 (153) | 41 → 41 (42) | 16 → 16 (16) | 5.8 → 5.7 (5.6) | 2.1 → 2.3 (2.2) | 0.70 → 0.73 (0.73) |
| triangles | insert | 456 → 485 (567) | 155 → 169 (176) | 50 → 50 (51) | 18 → 18 (18) | 6.0 → 6.0 (6.0) | 2.4 → 2.4 (2.4) | 0.75 → 1.0 (1.0) |
| triangles | delete | 557 → 538 (624) | 166 → 177 (190) | 53 → 54 (54) | 19 → 18 (19) | 5.6 → 5.7 (5.6) | 1.7 → 1.7 (1.7) | 0.32 → 0.50 (0.26) |
| triangles | mixed | 486 → 511 (596) | 155 → 158 (176) | 51 → 49 (50) | 18 → 18 (17) | 6.1 → 5.8 (6.0) | 2.0 → 2.0 (2.0) | 0.58 → 0.75 (0.63) |
| aggregates | insert | 382 → 412 (475) | 142 → 126 (170) | 44 → 43 (44) | 16 → 16 (17) | 6.0 → 6.0 (6.0) | 2.4 → 2.3 (2.3) | 0.98 → 0.93 (0.93) |
| aggregates | delete | 435 → 474 (629) | 147 → 145 (173) | 47 → 48 (51) | 18 → 17 (18) | 6.2 → 6.0 (6.0) | 2.4 → 2.3 (2.3) | 0.79 → 0.87 (0.77) |
| aggregates | mixed | 377 → 346 (512) | 140 → 133 (164) | 42 → 46 (46) | 16 → 17 (17) | 5.8 → 5.8 (5.8) | 2.4 → 2.4 (2.3) | 0.90 → 0.94 (0.91) |
| pairs | insert | 50 → 47 (48) | 14 → 14 (14) | 6.0 → 6.0 (5.9) | 0.80 → 3.5 (3.4) |  |  |  |
| pairs | delete | 0.68 → 1.6 (1.9) | 0.62 → 0.93 (1.0) | 0.36 → 0.96 (0.16) | 0.00 → 0.07 (0.00) |  |  |  |
| pairs | mixed | 3.2 → 3.2 (3.2) | 0.70 → 2.0 (2.0) | 0.63 → 0.97 (0.77) | 0.54 → 0.98 (0.25) |  |  |  |
| parity | insert | 38 → 38 (42) | 19 → 19 (18) | 5.1 → 5.2 (5.2) | 3.1 → 3.0 (3.1) |  |  |  |
| parity | delete | 5.9 → 6.1 (6.0) | 0.54 → 0.92 (0.94) | 0.55 → 0.92 (0.30) | 0.25 → 0.76 (0.06) |  |  |  |
| parity | mixed | 9.4 → 8.1 (8.3) | 2.9 → 2.8 (2.9) | 0.63 → 0.52 (0.52) | 0.55 → 0.93 (0.31) |  |  |  |
| roots | insert | 17 → 15 (15) | 7.6 → 7.8 (7.8) | 2.0 → 1.9 (2.0) | 0.83 → 1.0 (1.0) | 0.97 → 0.97 (0.85) |  |  |
| roots | delete | 24 → 23 (23) | 3.0 → 3.0 (3.0) | 0.80 → 0.59 (0.82) | 0.31 → 0.71 (0.22) | 0.18 → 0.60 (0.07) |  |  |
| roots | mixed | 14 → 14 (14) | 4.4 → 5.3 (5.8) | 1.4 → 1.3 (1.3) | 0.47 → 0.66 (0.54) | 0.51 → 0.85 (0.28) |  |  |
| squares | insert | 117 → 113 (115) | 40 → 42 (42) | 13 → 14 (14) | 4.8 → 4.9 (4.9) | 0.76 → 1.7 (1.8) | 0.83 → 0.86 (0.88) |  |
| squares | delete | 128 → 122 (128) | 44 → 44 (45) | 13 → 13 (12) | 4.3 → 4.3 (4.3) | 0.52 → 0.92 (0.95) | 0.18 → 0.48 (0.11) |  |
| squares | mixed | 121 → 118 (122) | 39 → 43 (42) | 13 → 14 (14) | 4.4 → 4.6 (4.5) | 0.65 → 1.4 (1.4) | 0.66 → 0.89 (0.48) |  |
| loads | insert | 204 → 213 (249) | 68 → 65 (71) | 22 → 23 (24) | 8.5 → 8.8 (8.8) | 2.9 → 3.0 (3.0) | 1.2 → 1.2 (1.2) |  |
| loads | delete | 247 → 253 (312) | 79 → 81 (88) | 27 → 25 (26) | 9.7 → 10 (9.9) | 3.3 → 3.2 (3.3) | 1.2 → 1.3 (1.2) |  |
| loads | mixed | 227 → 244 (282) | 75 → 81 (82) | 24 → 25 (24) | 8.9 → 8.8 (8.9) | 3.0 → 3.1 (3.1) | 1.3 → 1.3 (1.2) |  |
| bounded | insert | 59 → 63 (61) | 22 → 22 (23) | 7.2 → 6.9 (7.1) | 2.9 → 3.1 (3.1) | 0.75 → 1.3 (1.4) | 0.95 → 0.91 (0.91) |  |
| bounded | delete | 26 → 26 (28) | 12 → 11 (12) | 2.9 → 2.9 (2.9) | 0.53 → 0.85 (0.97) | 0.39 → 0.76 (0.21) | 0.12 → 0.35 (0.02) |  |
| bounded | mixed | 46 → 49 (49) | 15 → 15 (15) | 4.4 → 4.5 (4.3) | 1.6 → 0.83 (1.7) | 0.58 → 0.87 (0.53) | 0.60 → 0.86 (0.25) |  |
| mutual | insert | 18 → 18 (19) | 6.7 → 6.6 (7.2) | 2.5 → 2.8 (2.8) | 0.72 → 1.5 (1.5) |  |  |  |
| mutual | delete | 1.9 → 1.8 (1.8) | 0.50 → 0.85 (0.84) | 0.35 → 0.88 (0.22) | 0.02 → 0.31 (0.01) |  |  |  |
| mutual | mixed | 3.7 → 3.8 (3.7) | 2.0 → 2.0 (2.2) | 0.51 → 0.86 (0.56) | 0.54 → 0.92 (0.30) |  |  |  |
| filtered | insert | 24 → 21 (23) | 0.84 → 1.7 (1.8) | 0.77 → 1.1 (1.1) | 0.68 → 0.56 (0.59) | 0.54 → 0.59 (0.22) |  |  |
| filtered | delete | 19 → 20 (17) | 3.4 → 3.4 (3.3) | 0.77 → 1.4 (1.5) | 0.67 → 0.77 (0.37) | 0.45 → 0.56 (0.16) |  |  |
| filtered | mixed | 11 → 11 (12) | 5.0 → 3.6 (3.4) | 0.72 → 1.4 (1.3) | 0.69 → 0.76 (0.57) | 0.56 → 0.62 (0.23) |  |  |
| cocited | insert | 533 → 500 (682) | 180 → 187 (204) | 61 → 61 (63) | 24 → 25 (24) | 9.4 → 9.2 (9.2) | 3.7 → 3.8 (3.9) |  |
| cocited | delete | 782 → 745 (989) | 237 → 246 (329) | 81 → 80 (85) | 29 → 29 (30) | 10 → 10 (10) | 3.4 → 3.3 (3.4) |  |
| cocited | mixed | 609 → 570 (671) | 208 → 202 (235) | 66 → 68 (69) | 26 → 26 (26) | 9.5 → 9.5 (9.4) | 3.5 → 3.4 (3.4) |  |
| connected | insert | 12 → 12 (12) | 5.2 → 5.0 (5.0) | 0.74 → 1.8 (1.8) |  |  |  |  |
| connected | delete | 0.93 → 0.96 (0.13) | 0.84 → 0.89 (0.04) | 0.34 → 0.58 (–) |  |  |  |  |
| connected | mixed | 0.95 → 0.96 (0.43) | 0.93 → 0.96 (0.07) | 0.88 → 0.94 (–) |  |  |  |  |

**Validators.** A [validator](shacl.md) had the same budget: when validating the affected focus nodes had taken
half the work of a full validation, it stopped and validated all of them. Now only the search for them has a
budget. How many times as fast as a fresh validation `at` was, before → after, on 8,000 people, generated as in
the [section above](#shacl-validation-05) (52,567 triples and 10,697 focus nodes; a fresh validation of the base
takes 77 ms; both engines in turn as before, three repetitions each time; nothing was fitted here):

| Batch | 100 | 1,000 | 3,000 | 10,000 | 30,000 |
|---|---:|---:|---:|---:|---:|
| insert | 49 → 52 | 4.7 → 4.3 | 0.66 → 1.9 | 0.62 → 0.85 | 0.56 → 0.61 |
| delete | 43 → 42 | 4.2 → 4.1 | 0.63 → 1.3 | 0.49 → 0.66 | 0.20 → 0.19 |
| mixed | 43 → 44 | 4.4 → 4.4 | 0.64 → 1.7 | 0.57 → 0.76 | 0.37 → 0.41 |

What is left of the loss is the price of the difference: an update has to find the changed triples, and the
focus nodes that they reach, before it can validate those.

**Constraints that are SPARQL queries.** The example then takes the same changes with rules of the same
kind as [queries](shacl.md#constraints-that-are-sparql-queries): five `SELECT` queries (one groups and
counts, three have a `FILTER NOT EXISTS`) and a constraint component whose `ASK` query matches the
emails. They find the same 1,107 results on the base version. Both halves were run three times, on the
same machine on 2026-12-27 while others built on it (`build/shacl-bench-queries1.txt` to `3.txt`). The
table has the medians of the three runs under the dynamic policy, the ratio of those for the queries,
and their work, which was the same in every run:

| Change | SHACL Core: fresh ms | Update ms | Queries: fresh ms | Update ms | Ratio | Affected | Results | Work |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| insert 1 | 278.9 | 0.061 | 503.4 | 0.137 | 3,674× | 1 | 0 | 37 |
| insert 10 | 263.3 | 0.258 | 544.8 | 0.504 | 1,081× | 20 | 4 | 484 |
| insert 100 | 276.3 | 2.242 | 571.2 | 3.662 | 156× | 196 | 48 | 4,897 |
| delete 1 | 272.2 | 0.092 | 469.5 | 0.163 | 2,880× | 2 | 1 | 54 |
| delete 10 | 262.1 | 0.340 | 451.3 | 0.425 | 1,062× | 19 | 5 | 418 |
| delete 100 | 286.7 | 2.529 | 439.0 | 2.808 | 156× | 177 | 50 | 3,896 |
| an organization's name | 292.0 | 0.825 | 482.9 | 0.816 | 592× | 137 | 136 | 2,518 |
| person 0's email | 343.5 | 86.525 | 476.8 | 122.626 | 3.9× | 5,003 | 5,002 | 174,280 |
| the subclass axiom | 212.2 | 256.207 (rebuild) | 440.1 | 340.520 (rebuild) | 1.3× | – | 369 | 329,809 |

- A query costs up to about twice as much as the constraint of SHACL Core that says the same, fresh and
  in an update, and the updates concern the same nodes: the triples that a query can read lead back to
  the focus nodes in the same way as those of a path. (The deletions concern fewer nodes because no query
  asks for the class of an acquaintance, as `sh:class` does.)
- One plan of a query serves all focus nodes of a version. An update plans the queries that it runs
  again.
- Larger batches were measured later on the same day, in three runs of both halves. With the queries, 1,000
  insertions were followed at 12 to 14 times the speed of a fresh validation and 10,000 at 1.5 to 1.7
  times, and as many deletions at 15 to 18 and at 1.6 to 1.9 times. The batches of 10,000 do 0.8 to 0.9
  times the work of a full validation, so they go through only since [validating has no
  budget](#when-an-update-gives-up-05).

## Query engine (0.5)

The query engine was rebuilt for [statements that change a workspace](query.md#changing-a-workspace)
and the full read pipeline (issue #261). Read queries were measured before and after: a small
harness (kept with its raw output under the ignored `build/perf261/`, not part of the repository)
compiled twice, once against `chronograph-core` at `61e7b3e` (the commit the work started from)
and once against the new engine, with the workspace's release settings (`codegen-units = 1`,
thin LTO, Rust 1.100.1 `x86_64-pc-windows-gnu`). The graph: 20,000 nodes `v00000`…, 100,000
distinct random arcs with weights 1–9, node attributes `label` (`A`, `B` or `C`) and `x` (0–99),
edge attribute `type` (`R` or `S`), from a fixed xorshift seed. Each query ran twice untimed (the
first run builds the snapshot's dense adjacency), then in 11 batches of at least 20 ms; a
process reports the median time per run, and before and after processes alternated, five each.
The table gives the median over the five processes, and the allocations of one run. Every query
returned the same rows before and after. Intel Core i7-12700K, Windows 11, 2026-12-22; other
builds were running on the machine at the same time, so the numbers are indicative.

| Query | Before (µs) | After (µs) | After / before | Allocations |
|---|---:|---:|---:|---:|
| `RETURN 1 + 2 AS x` | 1.1 | 1.6 | 1.51 | 19 → 35 |
| `MATCH (n) WHERE id(n) = 'v00042' RETURN n` | 2,712 | 2,334 | 0.86 | 20,064 → 20,087 |
| `MATCH (n) RETURN count(*)` | 1,541 | 1,602 | 1.04 | 20,070 → 20,087 |
| `MATCH (n:A) WHERE n.x > 50 RETURN count(*)` | 2,799 | 1,388 | 0.50 | 23,363 → 3,393 |
| `MATCH (a:A)-[r:R]->(b:B) WHERE weight(r) < 5 RETURN count(*)` | 21,196 | 19,307 | 0.91 | 51,547 → 14,846 |
| `MATCH (a)-->(b)-->(c) WHERE id(a) = 'v00042' RETURN count(*)` | 2,698 | 2,363 | 0.88 | 20,092 → 20,127 |
| `MATCH (a)-[r]->(b) RETURN a.x AS x, count(*) AS c, sum(weight(r)) AS w ORDER BY c DESC, x LIMIT 10` | 62,231 | 60,896 | 0.98 | 422,049 → 522,017 |
| `MATCH (a)-[r]->(b) RETURN a, b, weight(r) AS w ORDER BY w DESC, a, b LIMIT 100` | 119,319 | 109,874 | 0.92 | 1,020,084 → 920,143 |
| `MATCH (a)-[*1..3]->(b) WHERE id(a) = 'v00042' RETURN count(DISTINCT b)` | 2,875 | 2,389 | 0.83 | 20,166 → 20,203 |
| `MATCH (a)-[r]->(b) RETURN a, b LIMIT 10` | 6.8 | 6.3 | 0.92 | 111 → 112 |
| `MATCH (a)-->(b)-->(c)-->(a) RETURN count(*)` | 343,498 | 285,708 | 0.83 | 614,245 → 614,265 |
| `MATCH (a:B)-->(b) RETURN DISTINCT b.x AS x ORDER BY x` | 25,264 | 22,933 | 0.91 | 160,824 → 140,754 |
| `MATCH (n {x: $x}) RETURN n ORDER BY n LIMIT 50` | 1,127 | 958 | 0.85 | 1,492 → 1,318 |
| `MATCH (a:C)-[r:S]->(b) RETURN a, collect(b) AS bs ORDER BY a LIMIT 20` | 25,093 | 21,945 | 0.87 | 150,608 → 124,531 |
| `MATCH (a)--(b) WHERE id(a) < id(b) RETURN count(*)` | 94,771 | 88,006 | 0.93 | 520,113 → 520,149 |
| `MATCH (n) RETURN sum(n.x * 2 + 1) AS s, avg(n.x) AS a, max(toString(n.x)) AS m` | 12,649 | 10,070 | 0.80 | 80,129 → 80,209 |

Every query that reads the graph took 0.50–1.04 times as long as before (geometric mean 0.86;
`MATCH (n) RETURN count(*)`, at 1.04, is within the run-to-run spread). Label tests no longer
allocate, which halves `MATCH (n:A) ...`. The fixed cost of a query grew by about 0.5 µs, which
only a query that reads nothing shows (`RETURN 1 + 2`): the planner builds more structure (the
segments between projections, operators, slot layouts), about 16 more small allocations. A first
version of the new engine was 9–15% slower than before on scans with a `WHERE` condition
(`id(n) = ...`, `n.x = ...`): its larger evaluator no longer inlined the variable lookup and the
attribute access. The evaluator now handles literals, variables, properties and operators itself
and calls out of line for everything else, and variable slots are found with FNV-1a instead of
SipHash; those changes produced the table above.

At the end of 0.5 the wheels of both versions were compared on GitHub (`compare.yml`, 2026-12-30, run 52816948261, seven rounds
in turn; 2,000 people with 8,000 relationships; called from Python). By then a pattern began with a
[lookup](#lookups-by-property-and-label):

| Query | 0.4 (µs) | 0.5 (µs) |
|---|---:|---:|
| `MATCH (a:Person) WHERE a.age > 60 AND a.city = 'C3' RETURN a.name` | 516 | 21 |
| `MATCH (a:Person {name: 'P1999'})-[:REPORTS_TO*]->(b) RETURN count(b) AS n` | 233 | 19 |
| `MATCH (a:Person {name: 'P7'})-[:KNOWS]->(b)-[:KNOWS]->(c) RETURN c.name ORDER BY c.name` | 231 | 20 |
| `MATCH (a:Person)-[:KNOWS]->(b)-[:KNOWS]->(a) RETURN count(*) AS n` | 6,250 | 2,340 |
| `MATCH (a:Person) RETURN a.city AS city, count(*) AS n, avg(a.age) AS age ORDER BY city` | 1,150 | 909 |

The last changes to the planner cost the first three about 3 µs each (18 to 21%; run 52812180364, against 5f3fbc11), and halved the time of the
fourth.

Statements run by `execute` on a branch of the same graph, measured with the same harness (median
of three processes of 11 runs; each run starts from a fresh `branch()`):

| Statement | Changes | Time |
|---|---|---:|
| `CREATE (:N {i: 1})` | 1 node | 5 µs |
| `UNWIND range(1, 10000) AS i CREATE (:N {i: i})` | 10,000 nodes | 28.7 ms |
| `MATCH (n) WHERE id(n) = 'v00042' SET n.x = 1` | 1 property | 5.0 ms |
| `MATCH (n) WHERE id(n) = 'v00042' RETURN n` | none | 4.8 ms |
| `MATCH (a)-[r:R]->(b) WHERE weight(r) = 1 SET r.weight = 2` | 5,702 weights | 61.0 ms |
| `MATCH (n:A) WHERE n.x < 10 DETACH DELETE n` | 668 nodes, 6,577 edges | 18.6 ms |
| `UNWIND range(0, 999) AS i MERGE (n:M {k: i % 100})` | 100 nodes | 711 ms |

The same `MATCH ... RETURN` as a query on the snapshot took 2.4 ms: a statement that read the
graph first built the dense adjacency of its workspace, about 2.5 ms here, which a snapshot
builds once and caches. `MERGE` matched its pattern against the whole graph for every row, so the
1,000 rows above scanned 20,000 nodes each. Neither is so any more, as the next section shows.

### Lookups by property and label

Since issue #269, a pattern that asks for an ID, a label, or a value or range of values of a
property finds its nodes through [indexes that follow the versions](query.md#results-and-errors),
and a statement reads the persistent state of its version directly until it has read so much
that building the dense adjacency costs less. Measured with the `query_lookups` example, which uses
only the public interface, compiled against the commit the work started from (`927a4a6`) and
against the new engine with the release settings of the workspace: 20,000 nodes and 100,000 random
arcs from a fixed seed, every node with a `label` (`A`, `B`, `C`, and one in 1,000 `Rare`), `x`
(0 to 99), a unique integer `k` and a unique string `mail`. Before and after ran alternately, three
processes each, and the table gives the medians of their results; every process reports the median
over 7 batches of at least 10 ms (*warm*), and over the first run on each of five versions, one
edit apart (*next version*). The last column is one run of the new engine on a graph ten times as
large. Intel Core i7-12700K, Windows 11, Rust 1.100.1 `x86_64-pc-windows-gnu`, 2026-12-26; other
builds kept the machine about 70% busy, so the numbers are indicative.

| Query (µs) | Warm: before | after | Next version: before | after | 200,000 nodes, warm |
|---|---:|---:|---:|---:|---:|
| `MATCH (n) WHERE id(n) = $id RETURN n.x` | 3,160 | 6.5 | 6,273 | 7.5 | 7.1 |
| `MATCH (n {mail: $mail}) RETURN n` | 2,684 | 4.8 | 4,976 | 4.3 | 5.6 |
| `MATCH (n) WHERE n.mail IN $mails RETURN n` (10) | 10,518 | 16.4 | 12,981 | 13.2 | 20.5 |
| `MATCH (n) WHERE n.k >= $lo AND n.k < $hi RETURN count(*)` (100) | 3,550 | 30.3 | 6,922 | 21.4 | 39.2 |
| `MATCH (n:Rare) RETURN n` (19; 211 in the large graph) | 1,912 | 9.0 | 4,411 | 8.1 | 67.6 |
| `MATCH (a {mail: $mail})-->(b)-->(c) RETURN count(*)` | 2,677 | 11.2 | 5,584 | 14.1 | 16.8 |
| `MATCH (a)-[:R]->(b {mail: $mail}) RETURN a` | 35,034 | 10.3 | 46,695 | 14.6 | 10.2 |
| `MATCH (n:A) RETURN n LIMIT 1` | 4.4 | 5.6 | 2,480 | 6.8 | 5.6 |
| `MATCH (n:A) WHERE n.x > 50 RETURN count(*)` (3,247) | 2,740 | 2,378 | 5,164 | 2,168 | 24,125 |
| `MATCH (a:A)-[r:R]->(b:B) WHERE weight(r) < 5 RETURN count(*)` | 19,581 | 17,596 | 20,884 | 19,355 | 253,406 |
| `MATCH (a)-->(b)-->(c)-->(a) RETURN count(*)` | 194,751 | 155,709 | 174,723 | 162,941 | 3,000,189 |

| Statement on a new branch (ms) | Before | After | 200,000 nodes |
|---|---:|---:|---:|
| `MATCH (n {mail: $mail}) SET n.x = 1` | 6.5 | 0.017 | 0.016 |
| `UNWIND range(0, 999) AS i MERGE (n:M {k: i % 100})` | 1,908 | 2.5 | 2.5 |
| `UNWIND range(0, 999) AS i MERGE (n:N {key: i})` | 2,654 | 6.8 | 9.2 |
| `UNWIND range(0, 999) AS i MATCH (a {k: i}), (b {k: i + 1}) CREATE (a)-[:NEXT]->(c)-[:NEXT]->(b)` | 6,514 | 7.7 | 14.7 |
| `MATCH (n:A) WHERE n.x < 10 DETACH DELETE n` | 24.9 | 26.2 | 573 |
| `UNWIND range(1, 10000) AS i CREATE (:N {i: i})` | 41.1 | 51.3 | 94.6 |
| 1,000 × `MERGE (n:N {key: $i}) ON CREATE SET n.v = 1 ON MATCH SET n.v = n.v + 1` in a row | 5,808 | 19.0 | 23.6 |

- **Lookups cost what they find**, also on a version that was never queried before: 100 to 3,400
  times less than trying the 20,000 nodes, and the same on a graph ten times as large.
- **The first lookup of a lineage builds its index**: 4.0 ms for `k`, 5.0 ms for `mail` and 6.1 ms for
  the labels of 20,000 nodes, about what the first query of a version took before (5.1 to 5.4 ms).
  Later versions take the index over with the changes since.
- **Queries that read most of the graph take as long as before.** Without a lookup, a query that
  follows the relationships of every node builds the dense adjacency at once; one that cannot be
  told beforehand starts over on it, and costs at most about twice as much, once per version.
- **Writes keep the indexes up to date**: 10,000 created nodes cost 1 µs more each on a workspace with
  four indexes.

**Long lists after `IN`** (#688). Where a list has more than a quarter of the nodes in it, looking for
every item would take longer than going through the nodes, and each node was compared with item after
item. Now the items are in a set. `MATCH (n) WHERE ... RETURN count(*)`, with a list of half of the nodes, in
milliseconds: medians of up to 25 runs, *before* one run of commit `d5248df`. Release wheels, CPython
3.13.17, Windows 11, Intel Core i7-12700K, limited to 30% of its processors, 2026-12-28.

| Nodes | `id(n) IN $ids`: before | after | `n.k IN $ks`: before | after | `UNWIND` of the list, then `id(n) = i`: before | after |
|---:|---:|---:|---:|---:|---:|---:|
| 5,000 | 117 | 1.2 | 115 | 0.9 | 1.7 | 1.3 |
| 10,000 | 471 | 2.6 | 471 | 1.9 | 3.2 | 2.8 |
| 20,000 | 1,743 | 7.3 | 1,843 | 4.9 | 8.0 | 5.7 |
| 40,000 | 7,172 | 11.6 | 7,187 | 10.7 | 14.1 | 11.5 |

With a quarter of 40,000 or 200,000 nodes in the list, both ways take about the same time (6 to 9 ms, and 47
to 51 ms), so that is where the engine changes from one to the other.

`FILTER(?x IN (...))` in SPARQL had the same defect (#693). For 4,000 solutions and a list of half of them it
takes 1.6 ms instead of 131 ms if they are IRIs, and 2.7 ms instead of 1,679 ms if they are numbers.

## Exact linear programs and multicommodity flows (0.5)

[`linear_program`, `LinearProgram` and `multicommodity_flow`](linear-programming.md) through the
Python API, measured by `scripts/bench_linear_programs.py` (release wheel, CPython 3.13.17, SciPy
1.18.1, Windows 11, Intel Core i7-12700K, 2026-12-27). *Before* is commit 59c0f32, whose simplex
priced by Dantzig's rule and updated its factors with an eta file, on the same data; *after* is the
engine of [decision 96](decisions.md) (#269). Other builds were running on the machine, so the times
are indicative; the pivots and rounds are the same in every run. The raw output is under
`build/perf269/`, which is not committed.

**Linear programs.** The fastest of 84 solves (three before), and of SciPy's HiGHS
(`linprog(method="highs")`, sparse matrices) on the same data. The transportation problems have
random supplies of 20–60 and demands that use 90% of them, with unit costs 1–40. The random programs
have about 12 coefficients per row in −9…9, right-hand sides 1–50 and upper bounds 1–10; the values
of the one with 1,000 variables are fractions with denominators of 51 digits. The numbers of a
result become `Fraction`s on the first access to a list, which is not part of these times: 2 ms for
the values of the largest transportation problem, nearly all of them zero, and 32 ms for its reduced
costs.

| Program | Variables | Rows | Before | Pivots | After | Pivots | HiGHS | Its iterations |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| transportation 12 × 30 | 360 | 42 | 2.7 ms | 237 | 0.5 ms | 49 | 2.1 ms | 56 |
| transportation 30 × 100 | 3,000 | 130 | 14.2 ms | 618 | 3.6 ms | 153 | 8.4 ms | 158 |
| transportation 60 × 200 | 12,000 | 260 | 68.6 ms | 2,055 | 15.5 ms | 279 | 30.9 ms | 329 |
| transportation 100 × 300 | 30,000 | 400 | 460 ms | 7,635 | 41.0 ms | 444 | 76.0 ms | 508 |
| transportation 200 × 600 | 120,000 | 800 | 4.93 s | 26,583 | 233 ms | 965 | 365 ms | 1,071 |
| random 50 × 30 | 50 | 30 | 1.0 ms | 92 | 0.2 ms | 14 | 1.5 ms | 15 |
| random 200 × 100 | 200 | 100 | 19.0 ms | 992 | 1.0 ms | 64 | 2.7 ms | 63 |
| random 500 × 250 | 500 | 250 | 368 ms | 6,025 | 6.1 ms | 192 | 5.9 ms | 172 |
| random 1,000 × 500 | 1,000 | 500 | 3.03 s | 24,694 | 14.7 ms | 358 | 14.2 ms | 414 |
| random 2,000 × 1000 | 2,000 | 1,000 | 690 ms | 7,360 | 52.2 ms | 819 | 38.5 ms | 830 |

- **As many pivots as HiGHS**, whose dual method is of the same kind. An exact answer takes less
  time than a floating-point one from HiGHS for the transportation problems and the small random
  programs, and at most 1.4 times as much for the others. The random program with 1,000 variables is
  solved 206 times as fast as before.
- **The basis of the floating-point simplex was always optimal.** No program needed an exact pivot,
  so the exact part was the solution of two systems by lifting and the check of the certificate.
  HiGHS agreed with every optimum (relative difference at most 8.4e-16).

**Agreement with HiGHS.** 5,000 random programs of up to 120 variables and constraints: integers,
tenths, coefficients of 0.001 to 4,000, and networks with coefficients of ±1, with variables and
constraints of every kind (1,582 optimal, 838 infeasible, 2,580 unbounded). HiGHS confirmed the
status and the optimum of 4,927. Its optima differ from the exact ones by at most 5.2e-8 times
max(1, |optimum|): relative to a large optimum, absolute for a small one. The largest difference is
5.14e-8, for the optimum 0.509 of program 4137; none of the others is above 2.2e-8. For the other 73
programs HiGHS gave none or another answer than the certificate, which the script then checks from the
definitions, in Python's fractions. 1 program needed the exact simplex, with 9 pivots. The two bounds, here
and for the programs above, are those of a second run (2026-12-28, commit ae9f7de4, the same pivots), which
subtracts the float of HiGHS from the exact optimum. The first run had rounded the optimum to a float before
that and so missed 262 of the 730 differences; its bound for the programs above was 8.6e-16.

**Multicommodity flows.** Square grids with capacities 5–30, random commodities whose demands are
1–6, and unit costs 1–9 for `"min_cost"`. The larger grids were not measured before.

| Grid (nodes, edges) | Commodities | Objective | Before | Rounds | Pivots | After | Rounds | Paths | Rows | Pivots |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 10 × 10 (100, 180) | 10 | max total | 0.3 ms | 1 | 10 | 0.2 ms | 1 | 10 | 62 | 10 |
| | | max concurrent | 9.8 ms | 52 | 274 | 1.2 ms | 1 | 93 | 177 | 40 |
| | | min cost | 1.0 ms | 6 | 35 | 0.6 ms | 1 | 20 | 73 | 16 |
| 20 × 20 (400, 760) | 40 | max total | 31.4 ms | 19 | 360 | 12.4 ms | 1 | 512 | 790 | 53 |
| | | max concurrent | 15.28 s | 134 | 58,545 | 38.1 ms | 5 | 533 | 776 | 803 |
| | | min cost | 119 ms | 34 | 1,423 | 21.3 ms | 5 | 190 | 475 | 165 |
| 30 × 30 (900, 1,740) | 100 | max total | 1.78 s | 24 | 10,579 | 63.8 ms | 1 | 1,326 | 1,838 | 172 |
| | | max concurrent | 244.67 s | 136 | 277,216 | 193 ms | 3 | 1,277 | 1,827 | 1,686 |
| | | min cost | 4.34 s | 41 | 26,793 | 145 ms | 6 | 745 | 1,270 | 825 |
| 40 × 40 (1,600, 3,120) | 200 | max total | | | | 290 ms | 1 | 2,824 | 3,308 | 415 |
| | | max concurrent | | | | 1.05 s | 2 | 2,640 | 3,267 | 4,313 |
| | | min cost | | | | 1.86 s | 10 | 2,748 | 2,637 | 8,848 |
| 50 × 50 (2,500, 4,900) | 300 | max total | | | | 753 ms | 1 | 4,366 | 5,199 | 1,389 |
| | | max concurrent | | | | 3.17 s | 2 | 4,108 | 5,156 | 7,547 |
| | | min cost | | | | 48.59 s | 16 | 6,765 | 4,392 | 61,321 |

- **The hard case is not hard any more.** The largest concurrent flow of 100 commodities took 245 s
  and 136 rounds, and takes 193 ms and 3.
- **Where that comes from**, as measured while the engine was built. Paths with the fewest edges
  among equally short ones took the 20 × 20 grid from 17 s to 0.9 s. First paths from prices took
  the 30 × 30 grid from 115 rounds to a few. Lifting takes 0.2 s for the last basis of the 50 × 50
  grid, whose factorization in rational numbers took 100 s. A pivot, 0.9 ms on the 30 × 30 grid
  before, takes about 0.1 ms with Forrest–Tomlin updates and hypersparse solves. For minimum costs,
  a price on what is not routed in place of phase 1, and twice as many passes for the first paths,
  saved 49% and 39% of the pivots on the two largest grids.
- **What is left** are minimum-cost flows of many commodities through a network that is nearly full:
  every round of the 50 × 50 grid takes thousands of pivots. From the same bases, HiGHS takes as
  many for such master problems.

**One commodity.** On square grids with random capacities 5–30, from one corner to the opposite one,
`multicommodity_flow` returns the value of `maximum_flow_value` (Dinic), but costs 1–2 orders of
magnitude more: 0.9 ms against 0.02 ms on 400 nodes, 7 ms against 0.1 ms on 2,500, and 31 ms against
0.5 ms on 10,000 nodes (48 pricing rounds, one path each).

**Scenarios** (#459). One program and 50 variants of it that differ in one cost, bound or right-hand
side, or in all right-hand sides by up to 5; medians, from the quietest of six runs.
`linear_program` builds each variant anew, `solve()` is that of a changed `LinearProgram`, and the
last one starts from the basis of the original.

| Program | Change | `linear_program` | `solve()` | `solve(basis=...)` | Pivots | With the basis |
|---|---|---:|---:|---:|---:|---:|
| transportation 30 × 100 | one cost | 4.3 ms | 2.0 ms | 1.2 ms | 154 | 4 |
| | one bound | 3.6 ms | 1.8 ms | 1.0 ms | 151 | 2 |
| | one right-hand side | 3.6 ms | 1.8 ms | 1.0 ms | 151 | 0 |
| | all right-hand sides | 4.1 ms | 1.8 ms | 1.8 ms | 114 | 30 |
| random 200 × 100 | one cost | 1.6 ms | 1.2 ms | 0.5 ms | 64 | 0 |
| | one bound | 1.3 ms | 0.9 ms | 0.5 ms | 63 | 4 |
| | one right-hand side | 1.7 ms | 1.2 ms | 0.5 ms | 64 | 0 |
| | all right-hand sides | 1.1 ms | 0.8 ms | 0.4 ms | 57 | 5 |
| transportation 60 × 200 | one cost | 20.0 ms | 8.4 ms | 5.7 ms | 283 | 8 |
| | one bound | 17.4 ms | 7.5 ms | 5.1 ms | 280 | 1 |
| | one right-hand side | 16.7 ms | 7.4 ms | 4.7 ms | 279 | 0 |
| | all right-hand sides | 15.2 ms | 5.6 ms | 5.2 ms | 215 | 35 |
| random 1,000 × 500 | one cost | 16.6 ms | 15.3 ms | 5.0 ms | 358 | 0 |
| | one bound | 18.8 ms | 17.0 ms | 6.0 ms | 393 | 4 |
| | one right-hand side | 19.6 ms | 19.3 ms | 7.3 ms | 374 | 1 |
| | all right-hand sides | 20.5 ms | 18.5 ms | 10.5 ms | 396 | 88 |

- **A basis saves the pivots**, nearly all of them after one change. What remains is the exact
  solution and the certificate, which every answer needs: 33% to 51% of the time of a solve from
  scratch for the random programs, 55% to 68% for the transportation problems. Against
  `linear_program` for every variant, a changed program and a basis are 2.0 to 3.7 times as fast.
- **Where pivots are cheap, it saves little time.** From scratch, the transportation problems start
  from an empty basis, whose first pivots cost next to nothing. After a change of all right-hand
  sides, the basis takes a quarter or a sixth of the pivots and about as much time.

**Resilience Lab.** The product families of the data script (`scripts/resilience_data.py` with its
defaults) are 84 flows of 3,846 commodities each on the network of 1,424 nodes and 6,866 arcs. They
took 62 s before and take 33 s, a median of 0.74 s and 0.39 s each, on the same busy machine (53 s
and 50 s before on a quieter one, in runs of 90 s and 88 s in all). The median master problem had 9
rounds, 12,811 paths and 5,361 rows, and has 1 round, 31,191.5 paths and 6,805 rows. The totals and
the lanes that the certificates price are the same; in 33 of the 41 events another split of the
undelivered demand among the families is returned, which is as good. The rest of the pipeline took
37.6 s and 37.7 s. On the lab's small test network (397 nodes, 1,741 arcs, 765 commodities), column
generation took 63 ms, the arc formulation of the same problem (5,988 variables, 2,929 rows), solved
by `linear_program`, 131 ms, and both gave 60,963 pallets per day (before).
`tests/python/test_resilience_lab.py` (33 tests, three runs of the small parameters with 40 events
each) took 38 s.

The replays (#270, same machine) add 25 s to the data script, 107 s in all: 132 timelines with 848
states. The minimum-cost flows of the goods took 14.8 s of it: 654 different networks of about
6,900 arcs, a median of 0.16 s each with eight solved at a time. Following the timelines (branch,
`apply_diff`, commit and `at()` of both indexes) and the courses of the 2,000 events took 6.4 s,
and comparing 162 states with fresh indexes 0.7 s. The report grew from 536 KiB to 803 KiB (121 to
167 KiB with gzip). In headless Chrome with software rendering the page played the replays at 57
to 60 frames a second at 1440 × 900 pixels, with 0.9 to 2.1 ms of script per frame. The test file
now has 41 tests and takes 44 s.

## Standing queries (0.5)

[Standing queries](standing-queries.md) against fresh queries, measured by the `standing_queries`
example. The graph: 20,000 nodes and 100,000 random arcs with weights 1–9 (half of them to a node
at most 8 positions away in either direction, so that short cycles are common), and a `label` of
`A` or `B` on a fifth of the nodes each, from a fixed SplitMix64 seed. For batches of 1, 10 and
100 random edits (45% arc insertions, 45% arc deletions, 10% label changes), each applied to 5
sibling branches of the base version, the example times `StandingQuery::at` from the base's
standing query with the dynamic policy (the conservative policy rebuilds on the deleted arcs),
`changes` from the base to the result, and a fresh `query` on the target twice: *cold* is the
first query on the new version, which builds the version's dense adjacency as every first query
on a version does, and *warm* the second. Outside the timed sections it checks that the standing
query's result equals the fresh result. Medians over the 5 scenarios; the ratios are the fresh
time divided by the update time; *seeds* and *delta* (matches lost plus matches gained) come from
the update's stats, *changed* is the number of rows in the change feed (added plus removed), and
*work* is the update's work units. Every update stayed incremental. Windows 11, Intel Core
i7-12700K, Rust 1.100.1 (`x86_64-pc-windows-gnu`), release build, 2026-12-22; other builds were
running on the machine, so the times are indicative. The raw output is under the ignored
`build/bench-standing/`.

| Query | Rows | Fresh query | Standing build | Build work |
|---|---:|---:|---:|---:|
| triangles: `MATCH (a)-->(b)-->(c)-->(a) RETURN a, b, c` | 11,118 | 204.9 ms | 254.2 ms | 6,262,436 |
| two-hop paths per node: `MATCH (a)-->(b)-->(c) WHERE a <> c RETURN a, count(*) AS paths` | 19,908 | 224.2 ms | 378.8 ms | 1,222,748 |
| label-filtered: `MATCH (a:A)-[r]->(b:B)-[s]->(c:A) RETURN a, b, c, weight(r) + weight(s) AS w` | 4,449 | 7.2 ms | 9.5 ms | 102,718 |

| Query | Batch | Update ms | Changes ms | Cold ms | Warm ms | Cold / update | Warm / update | Seeds | Delta | Changed | Work |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| triangles | 1 | 0.049 | 0.001 | 199.09 | 196.84 | 4,038× | 3,993× | 3 | 0 | 0 | 159 |
| | 10 | 0.131 | 0.001 | 198.88 | 195.52 | 1,523× | 1,497× | 27 | 6 | 6 | 1,379 |
| | 100 | 0.878 | 0.003 | 203.07 | 201.12 | 231× | 229× | 270 | 33 | 33 | 13,812 |
| two-hop paths per node | 1 | 0.138 | 0.002 | 212.60 | 216.81 | 1,542× | 1,572× | 2 | 12 | 14 | 55 |
| | 10 | 0.537 | 0.005 | 220.93 | 212.41 | 412× | 396× | 18 | 86 | 90 | 378 |
| | 100 | 4.558 | 0.049 | 211.38 | 208.48 | 46× | 46× | 180 | 905 | 1,006 | 4,046 |
| label-filtered | 1 | 0.048 | 0.001 | 9.96 | 7.87 | 206× | 163× | 2 | 0 | 0 | 15 |
| | 10 | 0.097 | 0.001 | 10.39 | 7.47 | 107× | 77× | 20 | 1 | 1 | 159 |
| | 100 | 0.571 | 0.004 | 10.39 | 7.14 | 18× | 13× | 388 | 17 | 17 | 2,480 |

- An update does the work of its delta queries, which grows with the partial matches through the
  changed elements and not with the graph: 159 units for one edit of the triangle query against
  6,262,436 for its evaluation. For one edit, an update was 163 to 4,038 times faster than a
  fresh query, and the advantage shrinks as batches grow, to 13–231 times for 100 edits.
- The aggregated query changes the most rows per edit: every two-hop path through a changed arc
  changes its start node's count, and the feed lists a changed group's old row as removed and
  its new row as added. Its updates write many more rows and group members into the persistent
  result, so they take more time per work unit than the others (4.6 ms for a median of 4,046
  units, against 0.9 ms for 13,812 for the triangles).
- A standing query's build (median of 3) costs 1.2–1.7 times a fresh query on the base (one run;
  the first, for the triangles, also built the base's dense adjacency): it keeps every match with
  its key, and with aggregation every match of every group (1.7 times, the two-hop count).
- The change feed from the base to the update was recorded by the update and took 1–49 µs.
- The first query on a new version builds the version's dense adjacency (about 2.5 ms for this
  graph, see [query engine](#query-engine-05)), which an update does not need: it reads the
  version's persistent structures. The label-filtered query reads little else, so its cold
  queries took 1.3–1.5 times as long as its warm ones.
- The conservative policy, the default, was not measured: it rebuilds on every batch that deletes
  an arc (or, for the label-filtered query, changes a label), which costs an evaluation like the
  build.

### Every clause that reads

Since issue #269, standing queries also maintain `OPTIONAL MATCH`, `UNWIND`, `WITH`, `UNION` and
relationships of variable length, which made `at` evaluate the query from scratch before. The same
example on the same graph, compiled against the commit the work started from (`927a4a6`) and
against the new engine; before and after ran alternately, three processes each, and the table gives
the medians of their results (each a median over 5 scenarios). *Cold* is the first fresh `query` on the
target with the new engine. 2026-12-26, otherwise as above; other builds kept the machine about 65%
busy.

| Query | Rows | Batch | `at` before (ms) | after (ms) | Cold query (ms) | Cold / after | Delta | Changed | Work |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `MATCH (a:A) OPTIONAL MATCH (a)-[r]->(b:B) WHERE weight(r) > 5 RETURN a, b` | 4,502 | 1 | 10.5 | 0.067 | 6.1 | 90× | 0 | 0 | 2 |
| | | 10 | 9.1 | 0.104 | 5.6 | 54× | 0 | 0 | 37 |
| | | 100 | 8.6 | 0.399 | 7.0 | 18× | 12 | 12 | 687 |
| `MATCH (a:A) UNWIND [1, 5, 9] AS w MATCH (a)-[r]->(b) WHERE weight(r) = w RETURN a, w, b` | 7,011 | 1 | 20.7 | 0.085 | 27.1 | 318× | 0 | 0 | 2 |
| | | 10 | 19.1 | 0.123 | 27.0 | 219× | 2 | 1 | 68 |
| | | 100 | 24.1 | 0.429 | 28.9 | 67× | 20 | 10 | 1,086 |
| `MATCH (a:A)-->(b) WITH b, count(*) AS n WHERE n > 2 MATCH (b)-->(c:B) RETURN b, n, c` | 1,662 | 1 | 23.1 | 0.096 | 19.6 | 205× | 0 | 0 | 5 |
| | | 10 | 24.5 | 0.238 | 18.1 | 76× | 4 | 1 | 66 |
| | | 100 | 21.4 | 0.954 | 19.7 | 21× | 77 | 16 | 1,050 |
| `MATCH ()-->(b) WITH b, count(*) AS n ORDER BY n DESC, b LIMIT 100 MATCH (b)-->(c) RETURN b, n, collect(c) AS cs` | 100 | 1 | 81.6 | 0.104 | 63.5 | 611× | 1 | 0 | 5 |
| | | 10 | 85.5 | 0.325 | 61.6 | 190× | 10 | 0 | 50 |
| | | 100 | 78.3 | 1.453 | 58.6 | 40× | 105 | 4 | 490 |
| `MATCH (a:A)-->(b:B) RETURN a, b UNION MATCH (a:A)<--(b:B) RETURN a, b` | 7,769 | 1 | 23.6 | 0.067 | 16.9 | 252× | 0 | 0 | 4 |
| | | 10 | 21.7 | 0.171 | 19.3 | 113× | 1 | 1 | 50 |
| | | 100 | 20.0 | 0.684 | 15.9 | 23× | 22 | 22 | 1,076 |
| `MATCH (a:A)-[*2..3]->(b:B) RETURN a, count(DISTINCT b) AS reach` | 4,166 | 1 | 158.3 | 0.185 | 161.9 | 875× | 10 | 4 | 163 |
| | | 10 | 191.0 | 0.888 | 154.5 | 174× | 39 | 32 | 1,705 |
| | | 100 | 174.8 | 10.024 | 169.6 | 17× | 601 | 563 | 25,854 |

- One edit costs 0.07 to 0.19 ms instead of a full evaluation: 150 to 860 times less than before.
  What grows with the batch is the work of the delta queries; for a relationship of variable
  length, that is the number of trails through each changed arc.
- The builds of these queries take 1.1 to 2.9 times as long as before (24.8 ms instead of 15.7 ms with
  `UNWIND`, 53.2 ms instead of 18.6 ms from the filtered groups), because they keep the rows and
  matches of every stage. The first or second update makes up for it.
- The queries that were maintained before do the same work with the same counts. An update takes 2 µs
  more for planning the stages, and up to 10% more in batches (measured on 5,000 nodes with 400 runs
  of each update).

## Ontology Studio (0.5)

The [Ontology Studio](ontology-studio.md)'s pipeline and interactive steps on its bundled data
(seed 7: two ontologies of 323 and 316 classes, 160 case reports, 5,204 triples once integrated, an
annotated one counted once),
with the WebAssembly module (`--profile wasm`). `node scripts/bench_ontology_studio.mjs` runs the
studio's logic (`site/demo/ontology/studio.js`) 7 times after a warm-up, each time with a fresh
module instance, and times every step around its engine calls with `performance.now()`. It checks that
the curation commits stayed incremental and that the merge finds the semantic conflict. After the last
timed step it compares the reasoner, the validator and the standing query of each of the 7 versions that
the timed steps made with fresh ones (those of the table, where it has one): every entailed and every
inferred triple, the unsatisfiable classes, the inconsistencies and every field of every validation result
as sets, and the standing query as a table, its columns and its rows in their order. None of these 21
comparisons per run found a difference. The browser column is the page's own timing table
(`window.studio.timings`) from three runs of `tests/site/ontology_studio_browser.mjs` in headless Chrome
159 on the built site. Windows 11, performance cores of an Intel Core i7-12700K, Node.js 26.15.1, Rust
1.100.1, 2026-12-27, commit f04804bf. The raw output is under the ignored `build/bench-ontology-studio/`.

| Step | Node.js median | Range | Chrome median (3 runs) |
|---|---:|---:|---:|
| engine: compile and instantiate (Chrome: with the fetch) | 10.7 ms | 9.92–11.9 ms | 87.0 ms |
| load: parse both ontologies, the shapes and the case reports | 17.0 ms | 16.0–19.0 ms | 43.4 ms |
| reason: build on the clinic's ontology | 51.1 ms | 49.7–51.4 ms | 67.8 ms |
| align | 31.0 ms | 29.6–31.9 ms | 46.8 ms |
| integrate (without repair) | 167.1 ms | 161.5–170.0 ms | 190.8 ms |
| reason: follow the integration (`index_at`) | 116.4 ms | 115.0–123.9 ms | 124.3 ms |
| validate: follow the integration (`index_at`, rebuilds) | 8.32 ms | 8.14–8.67 ms | 10.3 ms |
| reason: fresh build on the integrated version | 131.8 ms | 128.7–135.3 ms | |
| validate: fresh validation of the integrated version | 6.00 ms | 5.92–6.32 ms | |
| repair (exact, on the integrated version) | 236.5 ms | 228.8–241.3 ms | |
| commit the repair: reasoner update | 4.50 ms | 4.44–4.70 ms | |
| commit the repair: validator update | 0.34 ms | 0.32–0.35 ms | |
| curation commit: reasoner update (mean of a reject and an accept) | 0.41 ms | 0.38–0.43 ms | |
| curation commit: validator update | 0.04 ms | 0.04–0.05 ms | |
| curation commit: alignment standing query update | 0.10 ms | 0.10–0.11 ms | |
| reason: fresh build after the curation commit | 130.4 ms | 129.5–133.2 ms | |
| merge alice into main (with the index updates) | 9.36 ms | 8.86–9.68 ms | |
| resolve the conflict and merge bob (with the index updates) | 16.3 ms | 15.6–17.0 ms | |
| SPARQL: the uncoded diagnoses (a property path) | 3.36 ms | 3.21–3.65 ms | |
| export: Turtle with provenance | 9.94 ms | 9.41–10.5 ms | |
| export: Turtle with the entailments | 198.7 ms | 194.9–210.7 ms | |
| the page, from navigation to ready | | | 1,124 ms (1,103–1,337) |

- The page is ready about 1.1 seconds after navigation, and the engine's share of that (load,
  align, integrate, reason and validate, about 0.49 s in Chrome) is a bit less than half; the rest is
  fetching the module and the data and rendering.
- After the integration, every commit moves the three indexes incrementally: a curation commit
  updates the reasoner in 0.41 ms against 130 ms for a fresh build (320 times faster), the validator
  in 0.04 ms against 6.0 ms, and the alignment's standing query in 0.10 ms.
- That commit took the reasoner 18 ms on 2026-12-23, nearly all of it for the answer of `index_at`: it has
  the numbers of entailed and inferred triples, and every one of them was listed to be counted. A
  reasoner keeps the numbers now. On larger data it matters more: after ten new triples in 360,000
  entailed ones (60,000 people with a class, a name and somebody they know, RDFS), `index_at` took
  544 ms and takes 0.37 ms.
- The largest change is the integration itself (1,881 changed facts), and the reasoner follows it in 0.88
  of the time of a fresh build. On 2026-12-23 the update exceeded its work budget and rebuilt, which took
  22% longer than a fresh build; since then an update [estimates its losses](#when-an-update-gives-up-05).
  The validator rebuilds, because the search for the focus nodes that the integration reaches takes
  more than half a validation (8.3 ms in all, against 6.0 ms for a fresh one), and so does the
  alignment's standing query.
- The exact repair costs about 1.8 fresh reasoners: it builds one on the version's
  ontologies and then makes 20 incremental updates while it minimizes the conflicts.
- An export with the entailments counts what it wrote in the graph, for every format alike. That is the
  first SPARQL query on the new version and about 50 ms of the 199.
- Resolving a conflict takes longer now than in the table. Before and after the change, five alternating runs
  of 5 repetitions each on a busy machine had medians of 19.0 and 26.4 ms (2026-12-28, Node.js). It asks both
  versions in SPARQL [what belongs to the triple](ontology-studio.md#how-it-works), and the first SPARQL query
  on a version takes about 4 ms by itself. Accepting and rejecting are SPARQL updates since then: 3.8 ms for
  the commit where the edits took 0.05, beside about 6 ms for the content digest in either case.
- WebAssembly in Chrome took 1.1–1.5 times as long as in Node.js for the same steps (one thread
  in both), and 2.6 times for loading the documents.

## A version per event (0.5)

[Constellation](constellation.md) commits every event of a satellite network (4,528 nodes, about
11,200 links, 1,700 events per second of network time) and moves a route table to every version.
`node scripts/bench_constellation.mjs` runs its logic (`site/demo/constellation/network.js`) with the
WebAssembly module (`--profile wasm`), 5 times with a fresh instance. Each repetition runs the
network for 20 s of its time to warm up, then for 60 s flat out. The `advance` rows feed 20,000
events to the engine alone, 1,000 per request. Windows 11, Intel Core i7-12700K on its performance cores
(`start /high /affinity FFFF`), Node.js 26.15.1, Rust 1.100.1, 2026-12-25. The raw output is under
the ignored `build/bench-constellation/`.

Outside the timed blocks the script compares 80 of the tables that it timed, before they are released,
with Dijkstra's algorithm in JavaScript on the links that the orbits give for the moment: the first
table, the last ones of the run flat out, of each `advance` row, of the row with requests of its own and
of the row computed anew, those of the 60 versions of the past, whose time and links it compares as well,
and the last one of the network. The tables in between are not compared here. On the day of the figures
below it compared fewer: those of the `advance` rows and the network's newest one. A repetition with all
80 comparisons on 2026-12-26 found no difference.

| Figure | Median of 5 | Range |
|---|---:|---:|
| first version and its route table | 27 ms | 25–55 ms |
| the network flat out, orbits included | 180,670 versions/s | 170,691–183,099 |
| the same, the engine's share | 4.98 µs per version | 4.79–5.78 |
| `advance` without an index | 3.00 µs per version | 2.97–3.20 |
| `advance` with 1 route table | 4.45 µs per version | 4.30–5.01 |
| `advance` with 2 route tables | 6.92 µs per version | 6.38–8.30 |
| `advance` with 4 route tables | 10.6 µs per version | 10.2–11.1 |
| `advance` with 8 route tables | 18.2 µs per version | 16.8–19.6 |
| 1 route table with requests of its own for `commit`, `index_at` and `release` | 17.8 µs per version | 16.4–18.4 |
| the route table computed anew at every version | 526 µs per version | 515–585 |
| memory with five minutes of history (515,309 versions) | 125 MB | 125–125 |
| open a version of the past (`as_of`, median of 60) | 2.27 ms | 2.20–2.34 |
| the slowest of the 60 | 8.00 ms | 4.60–10.3 |
| open it and compute its routes (median of 60) | 2.86 ms | 2.79–2.99 |

- A table that follows costs a hundredth of one that is computed anew.
- Since 2026-12-26 a stretch of the history that is kept lasts 7.5 s instead of 10, and a log says what
  made each version. The memory in the table is measured with that, the times are older: the machine
  was busy with other builds, which allows comparisons only. In three runs, each with both programs
  in turn in one process (30 times 10 s of network time and 240 moments of the past for each), the
  medians per version were 1 to 4% higher and those of opening a version 22 to 28% lower.
- The two medians of 60 are the upper one of the two values in the middle: that is what the script took
  then. Now it takes the mean of the two, like the benchmark of the Ontology Studio. In five runs on a
  busy machine, on 2026-12-27, that made them 0.001 to 0.23 ms lower.
- One request for a list of commits takes a quarter of the time that three requests per commit take.
- In Python, `examples/constellation.py --seconds 60` took 5.3 µs per version, and the same loop in
  Rust 3.1 µs, of which the edit takes 1.2, the commit 0.3 and the index 1.6 (346 µs from scratch).
- A commit that changes one weight keeps 221 bytes in Rust when only the newest snapshot is held;
  before this work it was 270.

## Revert of merged commits (0.5)

`revert` of the commits that a merge brought in ([corrections](semantics.md#corrections-rebase-amend-and-revert);
[decision 73](decisions.md)), measured by `chronograph-bench revert --commits 100000 --merges
1000 --rep 7` (release build) on this change and on its base commit `b34d171` (the same benchmark
source built against the base's core, whose `revert` refuses merged-in commits). Two generated
histories, every commit adding one node: a linear history of 100,000 commits, where `revert` on
the tip undoes the commit at distance *d*; and 1,000 rounds of a main-line commit and a side
branch of four commits merged into it, where `revert` on the final tip undoes the last side
commit of the newest, the middle and the oldest round. *By hand* applies the same change with
`apply_diff(diff(commit, parent))` on a branch of the tip and commits it, with the change computed
outside the timed block; every revert's content was checked against it. 11 process runs of each
build, interleaved and pinned to one logical processor (`start /affinity`); the table gives the
median of the runs' medians of 7 repetitions, in µs (ranges for the most variable case).
Windows 11, Intel Core i7-12700K, Rust 1.100.1 (`x86_64-pc-windows-gnu`), 2026-12-23; other
builds were running on the machine, so the times are indicative. The raw output is under the
ignored `build/bench-revert/`.

| Commit reverted | Versions visited | `revert`, base | `revert`, this change | By hand |
|---|---:|---:|---:|---:|
| ancestor at distance 1 | 2 | 3.0 | 3.2 | 2.5 |
| ancestor at distance 100 | 101 | 3.1 | 3.1 | 2.5 |
| ancestor at distance 10,000 | 10,001 | 72.1 | 74.2 | 2.7 |
| ancestor at distance 99,999 | 100,000 | 1,089 (737–3,014) | 1,038 (819–2,264) | 2.8 |
| merged in the newest round | 3 | refused | 2.7 | 2.3 |
| merged 500 rounds earlier | 2,997 | refused | 12.5 | 2.4 |
| merged in the oldest round | 5,997 | refused | 24.9 | 2.4 |

- Finding a merged-in commit cost about 4 ns per version newer than it (24.9 µs for 5,997
  versions against 2.7 µs for 3); the revert itself costs what applying the change by hand
  costs.
- Ancestors: the search walks a chain of parents without heap operations, as the former lookup
  did. The medians differ by 0–7% (3% at distance 10,000); the walk across 100,000 versions is
  bound by memory latency and varied between runs by a factor of 2.8 (this change) and 4.1
  (base).
- Memory, the cost of the merge records: the final tip of the merged history held 2,119,556 heap
  bytes (its graph and its metadata) against 1,175,548 on the base, where the side branches'
  metadata was freed with their snapshots: 944,008 bytes more, 236 bytes per merged side commit
  of one change. Every version's metadata also grew by one pointer (208 instead of 200 bytes).
- Dropping the 100,000-commit chain took 14.6 ms against 14.0 ms (+4%). Dropping the merged
  history's tip took 0.75 ms against 0.40 ms, because it now also frees the 4,000 side commits,
  which the base freed earlier with their snapshots.

## Tables and rdflib graphs (0.5)

`scripts/bench_interop.py` does the same task in several ways. The edges are 1,000,000 random ones
between 100,000 nodes in a PyArrow table with `source`, `target` and `weight`, once as they are and
once with three more columns (one of three strings, an integer and a float), which become
attributes. *The rows of the table* are tuples of what `to_pylist()` gives for each column, made
within the measured time; *a list of tuples* exists before. The triples are an rdflib `Graph` of
200,000 random ones. 35,922 of them (18%) have a blank node: there are 17,961, each with its number and a
link from another node, that is with two triples. Before anything is timed, all ways of a task
must give the same content digest or equal Arrow tables, with the same names, types and order of the
columns. Medians and ranges of 5 repetitions in
changing order, in one process on the performance cores, with the garbage collector off inside the
timed calls. Windows 11, Intel Core i7-12700K, CPython 3.13.17, PyArrow 26.0.1, rdflib 7.6.0,
2026-12-27, commit f04804bf. The raw output is under the ignored `build/bench/`.

| Task | Way | ms (range) | Compared with the first |
|---|---|---:|---:|
| edges in | `from_arrow(table)` | 435 (373–469) |  |
|  | `from_edges` with the rows of the table | 1,319 (1,265–1,330) | 3.0× |
|  | `from_edges` with a list of tuples | 1,060 (1,016–1,248) | 2.4× |
| edges in, 3 attributes | `from_arrow(table)` | 2,133 (1,955–2,251) |  |
|  | `from_edges` with the rows of the table | 5,121 (4,892–5,371) | 2.4× |
|  | `from_edges` with a list of tuples | 4,304 (4,090–4,538) | 2.0× |
| parallel edges in, 3 attributes | `from_arrow(table)` | 2,213 (2,071–2,260) |  |
|  | `from_edges` with the rows of the table | 4,380 (4,248–4,591) | 2.0× |
|  | `from_edges` with a list of tuples | 3,470 (3,367–3,508) | 1.6× |
| edges out | `to_arrow(snapshot)` | 174 (166–196) |  |
|  | a table of the rows of `edges()` | 411 (395–431) | 2.4× |
| edges out, 3 attributes | `to_arrow(snapshot)` | 761 (741–779) |  |
|  | a table of the rows of `edges()` | 1,440 (1,417–1,484) | 1.9× |
| triples in | `rdf.from_rdflib(graph)` | 660 (630–720) |  |
|  | `rdf.parse` of the N-Triples that rdflib writes | 907 (864–1,355) | 1.4× |
| triples out | `rdf.to_rdflib(snapshot)` | 1,663 (1,493–1,880) |  |
|  | rdflib parsing `rdf.serialize(snapshot)` | 3,700 (3,405–3,787) | 2.2× |

- A table saves the objects of its rows and their conversion. What is left is the graph itself, which
  all ways build alike: the more of it there is per row, the smaller the difference.
- The attributes of a batch are now set with one lookup per edge ([decision 94](decisions.md)), for
  every importer. `from_edges` with the list of tuples with three attributes took 5.8 s (5.2–7.6)
  against 8.5 s (6.9–9.2) with the wheel of the commit before (6007fa5), in five processes each that
  took turns. Without attributes the two did not differ beyond the noise.
- `from_rdflib` saves the text, but not what `parse` does after reading it: labels of the blank nodes
  by content and the multigraph. In a separate run, reading the terms of 220,000 triples took
  0.47 of 1.6 s, half of it in rdflib's own iteration.
- `to_rdflib` spends most of its time in rdflib, which stores one triple after the other.

## Cancellation (0.5)

`scripts/bench_cancellation.py` calls every function of `chronograph.algorithms`, and functions of the
other engines, under [`cancellation(timeout=...)`](python-api.md#stopping-long-calls) and measures how
long after the end of that time the exception comes. The graphs are random ones (undirected, directed
and acyclic, with four edges per node), a path, a tree, a grid, a complete bipartite graph, a dense
graph and a tournament, from 100,000 nodes down to 1,000 until a function is done in time. (Functions
whose memory grows with the square of the nodes start at 1,000.) A second run lets the functions work
for 3 seconds on random graphs of 200,000 nodes. Windows 11, Intel Core i7-12700K, CPython 3.13,
2026-12-27; other builds ran at the same time. The raw output is under the ignored `build/bench/`.

| Milliseconds after the time was up | Timeouts of 50 and 200 ms | Timeout of 3 s |
|---|---:|---:|
| calls that were stopped (functions) | 2,758 (215) | 79 (58) |
| median | 0.7 | 7.0 |
| 95 % | 15.4 | 215 |
| 99 % | 36.8 | 527 |
| latest | 121 | 851 |

- These runs met only the first part of the work of a longer call. Since then the script also stops
  each call that takes up to 2 seconds (`--alone`) at 5, 10, 20, 40 and 80 % of its own time (`--parts`).
- With Ctrl+C, up to 50 ms come on top: that often a call in the main thread looks for signals.
- After 3 seconds, the latest calls were those of `ontology.reasoner` (851 ms), `datalog` (436 ms) and
  one that was reading millions of arguments (331 ms). Between the looks there is no such gap; what
  takes time is to release what was made or converted until then, and it depends on what else the
  machine does: nine more calls each, stopped after 0.25 to 5 seconds, were 6 to 230 ms, 3 to 53 ms and
  22 to 425 ms late.
- What the polls cost was measured with the wheel of the commit before and that of this change in turns:
  the 22 functions of `scripts/bench_library.py` without NetworkX, on the performance cores, 12 rounds
  of 9 repetitions with one thread and 9 rounds with all. By the geometric mean, a function takes 2.0 %
  longer with one thread and 2.2 % with all threads. (The wheel of the commit before differed from
  itself by -1.1 % and +0.3 % in the same rounds.) The most is 7 %, for `connected_components`, which
  takes 1.1 ms.

## Reproduce

```bash
python scripts/bench.py --profile smoke --run-id my-smoke && python scripts/bench_report.py build/bench/my-smoke
python scripts/bench.py --profile standard --run-id my-standard && python scripts/bench_report.py build/bench/my-standard
# Method C with the dynamic policy (A and B are measured again in the same run):
python scripts/bench.py --profile standard --families stream --policy dynamic --run-id my-dynamic
python scripts/bench_report.py build/bench/my-standard --compare build/bench/<earlier-standard-run>
# Repeat the published 0.2 runs with identical parameters (their plans come from gen-v1):
python scripts/bench.py --profile standard --generator gen-v1 --run-id my-standard-v1
python scripts/bench.py --profile standard --generator gen-v1 --families stream --policy dynamic --run-id my-dynamic-v1
python scripts/bench_report.py build/bench/my-standard-v1 --compare build/bench/standard-20261221
# The 0.4.0 before/after pairs: the same four commands in a worktree of each commit (ec08577, 58a0011):
python scripts/bench.py --profile standard --generator gen-v1 --run-id standard-20261222
python scripts/bench.py --profile standard --generator gen-v1 --families stream --policy dynamic --run-id standard-20261222-dynamic
python scripts/bench_indexes.py --profile standard --generator gen-v1 --run-id indexes-standard-20261222
python scripts/bench_report.py build/bench/standard-20261222 --compare build/bench/standard-20261222-base
python scripts/verify.py --profile bench          # smoke + standard with reports
gh workflow run bench.yml -f profile=preflight    # the same and the standard comparison with NetworkX
# Two persistent workers and a NetworkX oracle (installed wheel, NetworkX, also psutil outside Linux):
python scripts/bench_stream.py --size small --windows 2
python scripts/bench_stream.py --seconds 10800    # or: gh workflow run bench.yml -f profile=stream
python scripts/bench_stream.py --windows 3076     # replay the published edits, not the wall time
# Two builds of the wheel, a hundred operations from every part of the library: what has become slower, what faster?
# (The workflow "Compare two versions" does the same for two commits on a machine of GitHub.)
python scripts/bench_versions.py old/bin/python new/bin/python --rounds 5
# Python end to end (installed wheel + networkx==3.7 in the same environment):
python scripts/bench_python.py --driver --profile smoke --methods B,C,D --reps 5
python scripts/bench_python.py --driver --profile standard --methods B,C,D --reps 5 --nx-limit 10
python scripts/bench_python.py --driver --profile standard --methods B,C --reps 5 --policy dynamic
# The target profile as reported above, on one machine (some ten hours), or in ten parts on machines of GitHub (one hour):
python scripts/bench.py --profile target --scenarios 10 --reps 5 --warmup 1
gh workflow run bench.yml -f profile=target -f scenarios=10     # then: scripts/bench_report.py with the directories of all parts
# Graph storage each retained branch adds, by allocation (no index; exact byte counts):
cargo build --release --locked --manifest-path crates/chronograph-bench/Cargo.toml --target-dir target
target/release/chronograph-bench storage --profile standard --workload hub --kind sssp --edits 30 --out hub-30.json
# Analytics indexes (0.3): fresh build vs incremental at(), every result verified:
python scripts/bench_indexes.py --profile standard
python scripts/bench_indexes.py --profile standard --indexes flow --run-id my-flow
python scripts/bench_indexes.py --report build/bench/my-flow   # re-check and re-render summary.md
python scripts/bench_indexes.py --profile standard --indexes msf --run-id my-msf   # spanning forest only
# Dominator trees alone (five shared workloads and cfg):
python scripts/bench_indexes.py --profile standard --indexes dom --run-id my-dominators
# The graphs and plans of the published 0.3 runs, one repetition (work counters are deterministic):
python scripts/bench_indexes.py --profile standard --indexes scc,flow --reps 1 --warmup 0 --generator gen-v1 --run-id my-counters
# Algorithm library vs NetworkX (installed wheel + networkx==3.7 and SciPy in the same environment):
python scripts/bench_library.py --profile smoke
python scripts/bench_library.py --profile standard --run-id my-library
python scripts/bench_library.py --report build/bench/my-library
# Replication over HTTP against replication between directories:
cargo test --release --locked -p chronograph-core --test remote -- --ignored --nocapture
# Incremental Datalog: fresh evaluation vs at() on transitive closure and same generation:
cargo run --release --locked -p chronograph-core --example datalog_updates           # add -- --quick for the small graphs
# Queries and statements with lookups by ID, label and property (it also builds in older checkouts, for the times before):
cargo run --release --locked -p chronograph-core --example query_lookups             # add -- --quick for 2,000 nodes, -- --large for 200,000
# Standing queries: fresh queries vs StandingQuery::at for batches of 1, 10 and 100 edits:
cargo run --release --locked -p chronograph-core --example standing_queries          # add -- --quick for 2,000 nodes
# SHACL: fresh validation vs at() for batches of 1 to 10,000 changes on 131,364 generated triples (SHACL Core), then with queries:
cargo run --release --locked -p chronograph-core --example shacl_updates             # add -- --quick for 13,148 triples
# Ontologies: reasoning updates, alignment quality and repairs on generated ontologies:
cargo run --release --locked -p chronograph-core --example ontology_bench            # add -- --quick for the small sizes
python scripts/alignment_eval.py              # OAEI tracks; needs the installed package and rdflib, downloads 0.4 MB
# Exact linear programs, multicommodity flows and scenarios, and 5,000 random programs against HiGHS (needs SciPy):
python scripts/bench_linear_programs.py --large --repeat 9 --out build/linear-programs.json   # --quick for the small ones only
# RDF interchange: 1,090,000 generated triples through the N-Triples and Turtle parsers and writers:
target/release/chronograph-bench rdf --entities 200000 --rep 3 --out build/rdf-bench.json
# Arrow tables against tuples, rdflib graphs against text (installed wheel, pyarrow and rdflib in the same environment):
python scripts/bench_interop.py --edges 1000000 --triples 200000 --reps 5
# How soon stopped calls end, for all functions and after three seconds of work (installed wheel):
python scripts/bench_cancellation.py
python scripts/bench_cancellation.py --kinds undirected directed --nodes 200000 --timeouts 3
# SPARQL queries and updates on the same 1,090,000 triples as one snapshot:
target/release/chronograph-bench sparql --entities 200000 --rep 5 --out build/sparql-bench.json
# Ontology Studio: the page's pipeline and steps with the WebAssembly module (--profile wasm), then in a browser:
node scripts/bench_ontology_studio.mjs --repetitions 7
node tests/site/ontology_studio_browser.mjs build/site     # prints the page's own timings
# A version per event: Constellation's network on the WebAssembly module, and the same network in Python:
node scripts/bench_constellation.mjs --repetitions 5
python examples/constellation.py --seconds 60
# revert on long histories and merge records (the base: the same benchmark source built in a copy of b34d171):
target/release/chronograph-bench revert --commits 100000 --merges 1000 --rep 7 --out build/revert-bench.json
```

PowerShell: use `python scripts\bench.py ...` and `build\bench\...` paths. `bench_report.py
--update-docs` rewrites the matching generated section of this page (`--section` and, for
`--compare`, `--title` / `--note` name it). The 0.2 runs quoted on this page are
`smoke-20261221`, `standard-20261221`, `standard-20261221-dynamic`, `target-20261221`,
`python-smoke-20261221`, `python-standard-20261221` and `python-standard-20261221-dynamic`; that at a million vertices is
`target-20261230`, in ten parts; the 0.1
comparisons use `standard-20261220`, `standard-20261220-opt` and `target-20261220`; the 0.4.0 pairs
are `standard-20261222-base` / `standard-20261222`, `standard-20261222-base-dynamic` /
`standard-20261222-dynamic` and `indexes-standard-20261222-base` / `indexes-standard-20261222`. All
of them live under the ignored `build/bench/`.

To regenerate the 0.5 checks while GitHub still keeps the artifacts (90 days), use the run IDs
below. The first stream directory is a small check; the second is the timed run. After expiry,
use the commands above at `c001ccc1` to run the workloads again and substitute the new run
directories. Times will differ.

```bash
gh run download 52903904772 -n bench-stream -D build/stream-evidence
python scripts/bench_stream.py --update-docs build/stream-evidence/bench/stream-20261231T050026Z
gh run download 52903904827 -n bench-preflight -D build/preflight-evidence
runs=build/preflight-evidence/bench
python scripts/bench_report.py "$runs/standard-bench-20261231T045634Z" --update-docs --section standard-0.5
python scripts/bench_report.py "$runs/smoke-bench-20261231T045634Z" --update-docs --section smoke-0.5
library="$runs/library-standard-20261231T055618Z"
python scripts/bench_library.py --report "$library" &&
  python -c 'from pathlib import Path; from scripts import bench_report; import sys; bench_report.update_doc_section("library-0.5", Path(sys.argv[1]).read_text(encoding="utf-8"))' "$library/summary.md"
```
