# Performance

All numbers on this page were measured on the hardware named in each run header and generated from
saved raw data by `scripts/bench_report.py`; nothing is extrapolated. If a section says "not run",
there is no measurement behind it.

## Questions

1. **Storage impact** — is a persistent branch (B) cheaper than an independent adjacency copy (A)
   when every scenario is recomputed from scratch?
2. **Incremental impact** — is advancing an index into a branch (C) faster than recomputing on the
   same persistent branch (B), and where does it lose?
3. **Retention** — how much memory does each retained sibling version cost?

## Findings

Standard profile (50,000 vertices, 300,000 arcs, 100 branches × 30 edits per cohort), run
`standard-20261220-opt` after the kernel optimization described below; Windows 11, i7-12700K.
Ratios are medians of per-scenario pairs over 5 process repetitions (500 pairs per cell).

1. **Storage (A vs B).** Branching is `O(1)` (about 1.5 µs) instead of a 2.4–3.3 ms deep copy, and
   dropping a branch costs about 0.13 ms instead of 1.3–1.7 ms. A fresh Dijkstra over the persistent
   structure is still about 1.5× slower than over plain adjacency arrays (ring: 10.3 ms vs 7.0 ms),
   so per recomputed scenario A and B end up close: A/B = 0.83–1.10 on the four connected workloads
   (hub is the worst), while B is 2.9–4.1× faster when the source reaches only 10% of the graph
   (`components`), because A copies everything. For connectivity B is 1.8–2.8× faster than A.
2. **Incremental updates (B vs C).** When edits cannot improve anything or improve at most 1% of
   the distances, advancing the index is 8.9–223× faster than recomputing on the same branch
   (`nonimproving` 8.9–82×, `local` 10.9–223×, `decrease` 10–72× except `chain`); connectivity
   insertions 21–29×. The losses are equally real: when one edit improves most of the graph
   (`chain` global/decrease and `grid` global, a median of 97–100% of distances changed) the incremental
   propagation is 1.6–2.3× slower than a fresh build (B/C = 0.43–0.63; `ring` global 0.87).
   Deletions and weight increases are rebuilds: B/C = 0.97–1.05, no gain and no measurable
   penalty. Mixed histories (a weight increase in about half of the scenarios) land in between
   (1.2–56×).
3. **Retention.** With all 100 siblings of a cohort alive, one sibling costs 99–734 KiB of live heap
   for C versus 6.0–6.1 MiB for an adjacency copy (88–98% less); peak RSS 73–154 MiB versus
   714–736 MiB. A single version is the other way round: for directed graphs the persistent structure needs
   1.9–2.0× the live heap of plain adjacency arrays (14–15 MiB vs 7.4–7.6 MiB; 1.7× at 1M vertices),
   for undirected graphs 1.0–1.2×, so the memory advantage starts with the first retained branch.
4. **Whole workflow.** Including one-time setup and all six cohorts (600 scenarios, adverse ones
   included), C finishes 1.75–7.4× faster than A on `ring`, `grid`, `hub` and `components`, and
   ties on `chain` (1.02×), where most cohorts cascade through the whole graph. Ingesting into the
   persistent structure is 14.5–22× slower than building adjacency arrays for directed graphs
   (83–115 ms vs 5.1–5.7 ms; 7–8× for undirected graphs), which
   C recovers after 15–22 scenarios (218 on `chain`).
5. **Python, end to end.** Through the installed wheel on the same plans (ring), a branch plus
   probes costs 10.5 ms with a fresh index (B) and 0.17 ms incrementally (C, local edits), against
   450–463 ms for `networkx` 3.7 (`graph.copy()` plus `single_source_dijkstra_path_length`, which
   computes distances only) — 43× and 2,600× on the matched first 10 scenarios per cohort.
6. **Scale (stretch, reduced subset).** At 1,000,000 vertices and 10,000,000 arcs (ring, 10 branches
   × 100 edits per cohort, 3 repetitions, sampled verification) local edits were 523× faster
   incrementally, a global improvement touching 59% of the distances 1.47× faster, deletions broke
   even; a retained sibling cost 5.2 MiB (C) versus 183 MiB (A); one version took 410 MiB versus
   239 MiB and ingestion 6.0 s versus 0.17 s (35×). See the target section.

All predeclared tests pass on smoke, standard (both runs) and the reduced target run. The first standard run
(`standard-20261220`) exposed the slow recomputation path; the fix is described in
[decisions](decisions.md) (item 16) and the before/after tables below keep both runs.

**Run hygiene.** In `standard-20261220-opt`, 17 measured processes ran 1.5–2.5× longer in wall
time while the host compiled tests (connectivity repetition 1 for all methods between 23:00:50
and 23:02:57 local time, and `sssp/ring/stream/C` repetition 2). They remain in the data; the
[min–max] ranges show them, and medians across 5 repetitions and paired medians are robust to one
disturbed repetition. Method A, which does not use the library, changed by 0.89–1.08× between
the two standard runs (shortest paths 0.89–1.01×, connectivity 0.96–1.08×).

## Methodology

- **Harness**: `crates/chronograph-bench` (release build: `codegen-units = 1`, `lto = "thin"`), one
  method per process, driven by `scripts/bench.py` (1 warm-up + 5 measured process repetitions,
  method order rotated per repetition). Reports: `scripts/bench_report.py`; raw JSON, manifests
  (environment, commands, seeds, limits, toolchain, source fingerprint) and reports stay under the
  ignored `build/bench/<run-id>/`.
- **Generator** `gen-v1/splitmix64` (seed 20261220): five workloads — `ring` (ring + random
  shortcuts), `grid` (directed grid + local arcs), `components` (ten components; the source reaches
  10%), `hub` (hub ring with spokes and spoke–spoke arcs) and `chain` (weighted chain whose extra
  arcs are never shortcuts). IDs are `v` + 7 digits, so ID order equals numeric order for every
  method.
- **Profiles**: smoke 1,000 vertices / 5,000 edges / 10 siblings × 5 edits; standard 50,000 /
  300,000 / 100 × 30; target 1,000,000 / 10,000,000 / 1,000 × 100 (stretch).
- **Cohorts** (each scenario is a branch of the same baseline): `nonimproving` (insertions that
  cannot shorten anything), `local` (each edit lowers one distance by one where the improvement
  region — vertices reachable over tight arcs — is at most 1% of the graph divided by the number of
  edits), `global` (one zero-cost shortcut from the source into a large subtree), `decrease` (halve
  random weights), `delete` (remove random edges, the first on the shortest-path tree) and `mixed`
  (three commits: local improvements, non-improving insertions, decreases, and with probability ½ one
  weight increase). Connectivity uses undirected versions of the same workloads with `insert` and
  `delete` cohorts. The realized affected fraction of every scenario is measured, not assumed.
- **Methods**: **A** conventional independent copy of `Vec<Vec<(u32, u64)>>` adjacency lists +
  binary-heap Dijkstra (or BFS components) over integer IDs; **B** persistent branch + fresh index
  build; **C** persistent branch + incremental `at()` (with true rebuilds where required); **D**
  NetworkX (Python end-to-end only).
- **Timed phases per scenario**: branch (A: deep copy), edits, commit(s), index (Dijkstra / build /
  `at`), 64 probe queries, materialization (full distance diff against the baseline: A compares
  arrays, B/C call `Paths.diff`), drop. *branch→probe* = branch + edits + commits + index + probes.
  Timed blocks contain no I/O; results are consumed through `black_box`.
- **Verification**: every scenario of smoke and standard is compared on **all vertices** (unreachable
  included) with an independent oracle (CSR + ordered-set Dijkstra; union-find for connectivity)
  outside the timed blocks. Any mismatch makes `bench_report.py` refuse to produce tables.
- **Memory**: a counting global allocator in the benchmark binary reports live bytes (requested
  sizes) before/after setup, the peak during each cohort, bytes per retained sibling (retain family:
  all siblings of a cohort kept alive) and bytes left after dropping them. Peak RSS of every process
  is read from the OS by the runner. Live bytes and RSS are different quantities.
- **One-time vs per-scenario**: ingestion and the first index are reported separately from
  per-scenario costs.

Hypotheses declared before measuring (not facts): on the standard `local` cohort at least 90% of
scenarios improve at least one and at most 1% of distances; median paired branch→probe B/C ≥ 2.0;
C needs at least 50% less retained memory per sibling than A.

## Results

<!-- BENCH standard:START -->
### Run `standard-20261220-opt` — profile `standard`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 59.55 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 52.71 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 10.93 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 61.72 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 223.07 over 500 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 734.0 KiB vs A 6.0 MiB (88.0% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 99.0 KiB vs A 6.1 MiB (98.4% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 291.1 KiB vs A 6.0 MiB (95.3% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 407.4 KiB vs A 6.1 MiB (93.5% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 317.3 KiB vs A 6.1 MiB (94.9% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.118% / 21.406% | 9,444 [9,330–9,604] | 10,461 [10,371–10,485] | 165 [152–278] | 729 (500) | incremental 500 | 61.49× | 0.90× |
| ring | delete | 0.051% / 19.846% | 9,459 [9,357–9,631] | 10,459 [10,414–10,606] | 10,551 [10,369–20,584] | 29,618 (500) | rebuild 500 | 0.98× | 0.90× |
| ring | global | 71.998% / 92.692% | 10,457 [10,276–10,564] | 11,252 [11,216–11,404] | 12,221 [11,910–24,132] | 31,936 (500) | incremental 500 | 0.87× | 0.92× |
| ring | local | 0.191% / 0.314% | 10,372 [10,214–10,776] | 10,582 [10,419–10,817] | 173 [170–252] | 289 (500) | incremental 500 | 59.55× | 0.98× |
| ring | mixed | 0.077% / 2.720% | 9,553 [9,396–10,259] | 10,458 [10,413–10,644] | 9,952 [9,925–17,634] | 25,664 (500) | incremental 240, rebuild 260 | 1.18× | 0.91× |
| ring | nonimproving | 0.000% / 0.000% | 10,487 [10,387–17,258] | 10,551 [10,415–10,965] | 139 [133–228] | 247 (500) | incremental 500 | 74.83× | 1.00× |
| grid | decrease | 0.257% / 42.530% | 7,288 [7,262–7,730] | 8,220 [8,213–8,514] | 148 [145–150] | 1,387 (500) | incremental 500 | 57.66× | 0.89× |
| grid | delete | 0.080% / 70.954% | 7,338 [7,293–7,732] | 8,268 [8,213–8,335] | 8,474 [8,241–8,667] | 11,055 (500) | rebuild 500 | 0.98× | 0.90× |
| grid | global | 97.824% / 99.992% | 8,234 [8,164–8,766] | 8,570 [8,493–8,690] | 13,681 [13,547–13,771] | 16,278 (500) | incremental 500 | 0.63× | 0.97× |
| grid | local | 0.194% / 0.296% | 8,331 [8,192–8,722] | 8,227 [8,137–8,532] | 159 [153–169] | 231 (500) | incremental 500 | 52.71× | 1.01× |
| grid | mixed | 0.082% / 11.342% | 7,515 [7,365–7,586] | 8,217 [8,183–8,452] | 219 [212–250] | 9,742 (500) | incremental 260, rebuild 240 | 35.98× | 0.90× |
| grid | nonimproving | 0.000% / 0.000% | 8,439 [8,318–9,376] | 8,197 [8,171–8,738] | 124 [122–131] | 167 (500) | incremental 500 | 66.67× | 1.02× |
| components | decrease | 0.002% / 0.640% | 2,886 [2,842–3,017] | 962 [927–1,208] | 98.3 [92.4–106] | 147 (500) | incremental 500 | 10.12× | 2.93× |
| components | delete | 0.008% / 2.466% | 2,950 [2,768–3,024] | 990 [912–1,054] | 964 [941–977] | 1,202 (500) | rebuild 500 | 1.01× | 3.00× |
| components | global | 3.792% / 5.480% | 3,090 [2,974–3,164] | 990 [937–1,118] | 484 [464–510] | 699 (500) | incremental 500 | 2.13× | 3.12× |
| components | local | 0.189% / 0.298% | 3,756 [3,650–3,893] | 918 [889–951] | 80.0 [77.6–125] | 171 (500) | incremental 500 | 10.93× | 4.08× |
| components | mixed | 0.064% / 0.114% | 2,930 [2,833–3,034] | 971 [902–1,013] | 168 [153–212] | 1,111 (500) | incremental 255, rebuild 245 | 5.23× | 3.09× |
| components | nonimproving | 0.000% / 0.000% | 3,871 [3,805–3,937] | 968 [955–1,102] | 109 [101–142] | 172 (500) | incremental 500 | 8.92× | 3.86× |
| hub | decrease | 0.012% / 5.858% | 9,018 [8,788–9,671] | 10,791 [10,604–11,624] | 151 [143–158] | 217 (500) | incremental 500 | 72.07× | 0.83× |
| hub | delete | 0.012% / 1.822% | 9,026 [8,783–10,367] | 11,070 [10,639–11,531] | 10,867 [10,641–11,818] | 14,255 (500) | rebuild 500 | 1.00× | 0.83× |
| hub | global | 10.109% / 52.952% | 9,072 [9,056–9,369] | 10,940 [10,591–11,524] | 1,946 [1,752–2,036] | 6,913 (500) | incremental 500 | 5.71× | 0.84× |
| hub | local | 0.064% / 0.074% | 9,581 [9,203–9,813] | 10,887 [10,704–11,636] | 179 [172–186] | 226 (500) | incremental 500 | 61.72× | 0.85× |
| hub | mixed | 0.024% / 0.032% | 9,030 [8,863–9,682] | 10,716 [10,542–12,295] | 190 [182–207] | 12,349 (500) | incremental 285, rebuild 215 | 55.48× | 0.84× |
| hub | nonimproving | 0.000% / 0.000% | 10,117 [10,025–10,308] | 11,207 [10,952–11,777] | 136 [130–141] | 164 (500) | incremental 500 | 81.80× | 0.91× |
| chain | decrease | 97.282% / 99.974% | 9,941 [9,846–10,081] | 9,780 [9,726–9,985] | 21,017 [20,845–21,453] | 23,383 (500) | incremental 500 | 0.47× | 1.01× |
| chain | delete | 90.654% / 99.956% | 9,920 [9,830–9,990] | 9,761 [9,696–10,027] | 9,882 [9,715–9,899] | 10,840 (500) | rebuild 500 | 1.00× | 1.01× |
| chain | global | 99.674% / 99.996% | 10,452 [10,417–10,534] | 10,020 [9,945–10,202] | 23,526 [23,458–23,795] | 25,266 (500) | incremental 500 | 0.43× | 1.03× |
| chain | local | 0.032% / 0.032% | 10,736 [10,712–10,840] | 9,782 [9,602–9,918] | 44.2 [43.0–44.6] | 51.5 (500) | incremental 500 | 223.07× | 1.10× |
| chain | mixed | 38.222% / 98.948% | 10,059 [10,014–10,136] | 9,814 [9,743–9,930] | 6,158 [5,997–6,203] | 10,589 (500) | incremental 265, rebuild 235 | 1.63× | 1.02× |
| chain | nonimproving | 0.000% / 0.000% | 11,041 [11,010–11,096] | 9,941 [9,868–10,273] | 133 [130–135] | 169 (500) | incremental 500 | 75.76× | 1.10× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 6,959 [6,717–7,143] | 2,900 [2,845–3,118] | 2,904 [2,776–3,016] | 3,553 (500) | rebuild 500 | 1.02× | 2.30× |
| ring | insert | n/a | 7,086 [6,903–7,289] | 3,063 [2,996–3,276] | 126 [119–130] | 157 (500) | incremental 500 | 24.86× | 2.30× |
| grid | delete | n/a | 5,232 [5,082–5,421] | 2,350 [2,201–2,396] | 2,302 [2,223–2,548] | 2,981 (500) | rebuild 500 | 0.99× | 2.24× |
| grid | insert | n/a | 5,516 [5,393–5,664] | 2,518 [2,434–2,704] | 120 [110–122] | 153 (500) | incremental 500 | 22.24× | 2.16× |
| components | delete | n/a | 6,988 [6,545–12,354] | 2,865 [2,576–3,331] | 2,887 [2,831–3,315] | 3,794 (500) | rebuild 500 | 0.97× | 2.47× |
| components | insert | n/a | 7,376 [7,005–7,912] | 3,154 [2,807–3,333] | 135 [125–140] | 166 (500) | incremental 500 | 23.23× | 2.38× |
| hub | delete | n/a | 6,699 [6,310–13,430] | 3,768 [3,190–7,320] | 3,420 [3,047–7,483] | 8,782 (500) | rebuild 500 | 1.05× | 1.81× |
| hub | insert | n/a | 7,466 [7,134–13,707] | 3,641 [3,052–7,534] | 130 [118–214] | 239 (500) | incremental 500 | 28.66× | 2.02× |
| chain | delete | n/a | 5,825 [5,814–11,060] | 2,082 [2,055–3,722] | 2,037 [2,030–3,650] | 4,479 (500) | rebuild 500 | 1.01× | 2.81× |
| chain | insert | n/a | 6,432 [6,346–12,173] | 2,508 [2,431–4,413] | 119 [116–225] | 246 (500) | incremental 500 | 21.16× | 2.59× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / chain / global: B/C = 0.43× (500 pairs)
- sssp / chain / decrease: B/C = 0.47× (500 pairs)
- sssp / grid / global: B/C = 0.63× (500 pairs)
- sssp / ring / global: B/C = 0.87× (500 pairs)
- conn / components / delete: B/C = 0.97× (500 pairs)
- sssp / ring / delete: B/C = 0.98× (500 pairs)
- sssp / grid / delete: B/C = 0.98× (500 pairs)
- conn / grid / delete: B/C = 0.99× (500 pairs)
- sssp / chain / delete: B/C = 1.00× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 4,734 | 3.60 | 0.00 | 2,213 | 0.40 | 14.2 | 1,992 |
| conn | delete | B | 1.30 | 89.5 | 4.60 | 2,830 | 23.2 | 0.00 | 100 |
| conn | delete | C | 1.40 | 88.3 | 4.80 | 2,774 | 21.5 | 0.00 | 99.2 |
| conn | insert | A | 4,791 | 20.2 | 0.00 | 2,296 | 0.40 | 14.1 | 2,159 |
| conn | insert | B | 1.40 | 99.3 | 4.80 | 2,958 | 24.7 | 0.10 | 106 |
| conn | insert | C | 1.40 | 97.2 | 4.70 | 7.40 | 15.4 | 0.00 | 56.2 |
| sssp | decrease | A | 2,447 | 2.30 | 0.00 | 6,981 | 0.50 | 27.1 | 1,265 |
| sssp | decrease | B | 1.50 | 104 | 4.60 | 10,317 | 22.2 | 161 | 129 |
| sssp | decrease | C | 1.60 | 105 | 4.60 | 40.8 | 10.9 | 12.2 | 85.5 |
| sssp | delete | A | 2,446 | 1.50 | 0.00 | 6,989 | 0.50 | 27.4 | 1,263 |
| sssp | delete | B | 1.40 | 106 | 4.60 | 10,357 | 22.1 | 152 | 129 |
| sssp | delete | C | 1.60 | 107 | 4.50 | 10,529 | 22.6 | 158 | 134 |
| sssp | global | A | 2,591 | 7.70 | 0.00 | 7,619 | 0.50 | 27.1 | 1,336 |
| sssp | global | B | 1.40 | 115 | 4.60 | 11,139 | 22.2 | 2,155 | 140 |
| sssp | global | C | 1.50 | 117 | 4.60 | 12,761 | 23.1 | 2,204 | 134 |
| sssp | local | A | 3,199 | 6.50 | 0.00 | 7,200 | 0.60 | 28.7 | 1,691 |
| sssp | local | B | 1.50 | 104 | 4.50 | 10,448 | 22.4 | 164 | 128 |
| sssp | local | C | 1.60 | 106 | 4.60 | 54.9 | 10.8 | 18.1 | 85.2 |
| sssp | mixed | A | 2,492 | 5.70 | 0.00 | 7,082 | 0.50 | 27.6 | 1,277 |
| sssp | mixed | B | 1.50 | 113 | 8.70 | 10,329 | 22.1 | 154 | 130 |
| sssp | mixed | C | 1.60 | 115 | 9.00 | 9,861 | 18.9 | 143 | 128 |
| sssp | nonimproving | A | 3,336 | 9.10 | 0.00 | 7,271 | 0.60 | 30.3 | 1,749 |
| sssp | nonimproving | B | 1.50 | 116 | 4.70 | 10,433 | 22.3 | 145 | 141 |
| sssp | nonimproving | C | 1.60 | 116 | 5.10 | 8.10 | 10.7 | 0.40 | 84.5 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 6,912.1 [6,906.2–8,206.4] | 6,982.7 [6,896.3–7,081.7] | 3,272.2 [3,237.5–8,094.9] | 2.11× | 2.13× | 92.0 | 6,216.1 | 15 scenarios |
| sssp | grid | 600 | 5,647.0 [5,598.1–6,186.2] | 5,608.1 [5,587.1–5,763.6] | 3,223.6 [3,129.2–3,298.4] | 1.75× | 1.74× | 87.4 | 4,185.0 | 21 scenarios |
| sssp | components | 600 | 2,730.7 [2,707.9–2,748.7] | 788.7 [723.8–819.2] | 371.1 [366.6–391.4] | 7.36× | 2.13× | 86.2 | 4,079.7 | 22 scenarios |
| sssp | hub | 600 | 6,528.9 [6,394.2–7,016.5] | 7,014.3 [6,927.0–7,523.0] | 2,182.8 [2,118.6–2,359.8] | 2.99× | 3.21× | 117.4 | 7,454.5 | 16 scenarios |
| sssp | chain | 600 | 7,155.7 [7,128.9–7,200.9] | 7,045.3 [6,968.9–7,179.9] | 7,018.7 [6,997.9–7,187.0] | 1.02× | 1.00× | 81.1 | 372.9 | 218 scenarios |
| conn | ring | 200 | 1,844.7 [1,773.8–1,924.3] | 722.7 [711.7–772.4] | 410.4 [393.9–436.0] | 4.50× | 1.76× | 72.2 | 7,526.2 | 10 scenarios |
| conn | grid | 200 | 1,425.7 [1,373.6–1,453.6] | 576.4 [540.0–606.8] | 321.0 [311.7–351.7] | 4.44× | 1.80× | 49.2 | 5,786.7 | 9 scenarios |
| conn | components | 200 | 1,869.7 [1,760.8–2,871.0] | 729.7 [648.5–806.4] | 413.5 [411.8–469.6] | 4.52× | 1.76× | 74.6 | 7,646.6 | 10 scenarios |
| conn | hub | 200 | 1,792.7 [1,717.9–3,875.9] | 873.4 [730.4–1,906.1] | 483.5 [434.4–1,187.1] | 3.71× | 1.81× | 85.8 | 6,991.1 | 13 scenarios |
| conn | chain | 200 | 1,635.2 [1,600.9–3,514.4] | 562.1 [552.1–1,128.7] | 317.9 [312.4–621.0] | 5.14× | 1.77× | 68.8 | 6,920.2 | 10 scenarios |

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
| sssp | ring | A | 5,521 | 7,676 | 7.6 MiB | 46.2 MiB | 730.7 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | ring | B | 92,759 | 12,135 | 15.1 MiB | 72.7 MiB | 144.7 MiB | 894.3 KiB (100) | 283.6 KiB |
| sssp | ring | C | 93,734 | 11,519 | 15.1 MiB | 72.7 MiB | 141.9 MiB | 317.3 KiB (100) | 289.1 KiB |
| sssp | grid | A | 5,221 | 5,046 | 7.4 MiB | 45.2 MiB | 718.9 MiB | 6.0 MiB (100) | 213.3 KiB |
| sssp | grid | B | 85,355 | 9,248 | 14.9 MiB | 71.3 MiB | 146.4 MiB | 890.4 KiB (100) | 283.6 KiB |
| sssp | grid | C | 86,688 | 8,919 | 14.9 MiB | 71.3 MiB | 145.1 MiB | 291.1 KiB (100) | 289.1 KiB |
| sssp | components | A | 5,444 | 711 | 7.6 MiB | 46.2 MiB | 730.5 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | components | B | 100,132 | 1,614 | 14.3 MiB | 72.7 MiB | 72.7 MiB | 156.2 KiB (100) | 283.6 KiB |
| sssp | components | C | 90,676 | 1,488 | 14.3 MiB | 72.7 MiB | 72.7 MiB | 99.0 KiB (100) | 289.1 KiB |
| sssp | hub | A | 5,143 | 7,411 | 7.6 MiB | 47.6 MiB | 735.5 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | hub | B | 105,774 | 11,739 | 15.1 MiB | 72.5 MiB | 159.3 MiB | 996.0 KiB (100) | 283.6 KiB |
| sssp | hub | C | 115,173 | 12,587 | 15.1 MiB | 72.5 MiB | 154.1 MiB | 407.4 KiB (100) | 289.1 KiB |
| sssp | chain | A | 5,689 | 7,564 | 7.4 MiB | 44.3 MiB | 714.1 MiB | 6.0 MiB (100) | 213.3 KiB |
| sssp | chain | B | 82,740 | 10,642 | 14.8 MiB | 70.9 MiB | 144.2 MiB | 880.5 KiB (100) | 283.6 KiB |
| sssp | chain | C | 83,752 | 10,379 | 14.8 MiB | 70.9 MiB | 146.9 MiB | 734.0 KiB (100) | 289.1 KiB |
| conn | ring | A | 11,436 | 2,380 | 13.8 MiB | 66.1 MiB | 1.2 GiB | 10.5 MiB (100) | 211.1 KiB |
| conn | ring | B | 85,654 | 3,459 | 13.6 MiB | 82.4 MiB | 109.7 MiB | 510.0 KiB (100) | 217.2 KiB |
| conn | ring | C | 82,108 | 3,301 | 13.6 MiB | 82.5 MiB | 109.1 MiB | 295.4 KiB (100) | 222.7 KiB |
| conn | grid | A | 7,470 | 1,809 | 9.2 MiB | 48.8 MiB | 838.1 MiB | 7.2 MiB (100) | 211.1 KiB |
| conn | grid | B | 57,479 | 2,596 | 11.1 MiB | 60.2 MiB | 98.1 MiB | 504.2 KiB (100) | 217.2 KiB |
| conn | grid | C | 56,044 | 2,480 | 11.1 MiB | 60.2 MiB | 97.7 MiB | 289.6 KiB (100) | 222.7 KiB |
| conn | components | A | 12,133 | 2,471 | 13.8 MiB | 65.2 MiB | 1.2 GiB | 10.5 MiB (100) | 211.1 KiB |
| conn | components | B | 89,205 | 3,649 | 13.6 MiB | 82.3 MiB | 109.5 MiB | 510.2 KiB (100) | 217.2 KiB |
| conn | components | C | 86,044 | 3,226 | 13.6 MiB | 82.3 MiB | 109.1 MiB | 298.6 KiB (100) | 222.7 KiB |
| conn | hub | A | 12,016 | 2,413 | 11.9 MiB | 63.0 MiB | 1.0 GiB | 9.2 MiB (100) | 211.1 KiB |
| conn | hub | B | 85,947 | 4,102 | 12.6 MiB | 76.5 MiB | 112.6 MiB | 540.6 KiB (100) | 217.2 KiB |
| conn | hub | C | 95,684 | 4,797 | 12.6 MiB | 76.5 MiB | 112.7 MiB | 326.0 KiB (100) | 222.7 KiB |
| conn | chain | A | 10,660 | 1,671 | 13.3 MiB | 64.1 MiB | 1.1 GiB | 10.2 MiB (100) | 211.1 KiB |
| conn | chain | B | 75,589 | 2,115 | 13.4 MiB | 79.7 MiB | 108.6 MiB | 503.9 KiB (100) | 217.2 KiB |
| conn | chain | C | 78,887 | 2,274 | 13.4 MiB | 79.7 MiB | 106.5 MiB | 289.3 KiB (100) | 222.7 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH standard:END -->

<!-- BENCH compare:START -->
### Before/after the kernel optimization: `standard-20261220` → `standard-20261220-opt` (profile `standard`)

Same generator, seeds, profile, harness flags and machine; only the library changed (see `docs/decisions.md`, item 16). Method A does not use the library, so its ratio measures run-to-run drift. Ratios are after/before of the median branch→probe time (lower is faster); geometric mean and range over all workload × cohort cells of the stream family.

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

Complete repeated workflow (stream family), median total ms before → after:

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

## Target profile (stretch, reduced)

Run `target-20261220`: 1,000,000 vertices and 10,000,000 arcs, **reduced and labelled**: `ring`
workload and shortest paths only, 10 branches × 100 edits per cohort (instead of 1,000), 1 warm-up + 3
measured process repetitions, all three methods on identical plans. A pilot (3 branches per method,
no verification) estimated the retained-sibling peak at 3.8 GB for A against a cap of 5.7 GB (50% of
the available RAM), so no retain limit was needed; measured peaks were 2.8 GiB (A) and 2.0 GiB (B, C).
Verification is **sampled**: in every scenario 2,000 vertices drawn with a seeded generator are
compared with a full oracle Dijkstra outside the timed blocks (0 mismatches). Results at this scale are
measured, not extrapolated, and cover only this subset: local edits 523× faster incrementally (B/C),
a global improvement touching 59% of the distances 1.47× faster, deletions break even (rebuild); one
version takes 410 MiB of live heap in the persistent structure versus 239 MiB as adjacency arrays,
while each retained sibling costs 5.2 MiB (C) versus 183 MiB (A); ingestion takes 6.0 s versus 0.17 s.
The full target configuration (5 workloads, both kinds, 1,000 branches per cohort, 5 repetitions) was
not run: 360 processes with 6,000 shortest-path scenarios each, at 0.6–1.5 s per scenario including
sampled verification, would take several hundred hours on this machine.

<!-- BENCH target:START -->
### Run `target-20261220` — profile `target`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Processes: 24 (1 warm-up + 3 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `sample` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Reduced runs (identical for all methods): retain limit none, scenario override 10.
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 30/30 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 522.54 over 30 pairs | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 5.2 MiB vs A 183.1 MiB (97.2% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.016% / 0.195% | 497,695 [497,636–501,120] | 614,644 [608,341–615,420] | 873 [865–897] | 2,475 (30) | incremental 30 | 704.73× | 0.82× |
| ring | delete | 0.003% / 0.038% | 506,194 [503,166–506,597] | 602,355 [601,923–614,388] | 595,881 [590,353–596,266] | 672,125 (30) | rebuild 30 | 1.00× | 0.85× |
| ring | global | 58.981% / 74.031% | 603,192 [602,527–607,397] | 727,111 [712,148–737,200] | 530,264 [528,623–535,377] | 690,951 (30) | incremental 30 | 1.47× | 0.83× |
| ring | local | 0.050% / 0.077% | 513,830 [498,192–516,074] | 605,363 [600,820–679,837] | 1,175 [1,174–1,224] | 1,417 (30) | incremental 30 | 522.54× | 0.82× |
| ring | mixed | 0.015% / 0.030% | 496,438 [493,552–506,453] | 609,926 [608,393–617,817] | 584,268 [568,515–587,944] | 655,807 (30) | incremental 12, rebuild 18 | 1.08× | 0.81× |
| ring | nonimproving | 0.000% / 0.000% | 534,242 [525,179–537,686] | 610,564 [608,645–643,251] | 744 [735–758] | 939 (30) | incremental 30 | 838.83× | 0.84× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / ring / delete: B/C = 1.00× (30 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | decrease | A | 60,879 | 29.0 | 0.00 | 439,028 | 1.40 | 640 | 29,791 |
| sssp | decrease | B | 1.60 | 636 | 9.60 | 608,694 | 39.0 | 3,187 | 1,661 |
| sssp | decrease | C | 1.75 | 635 | 10.0 | 205 | 30.4 | 53.6 | 450 |
| sssp | delete | A | 60,459 | 10.2 | 0.00 | 445,693 | 1.40 | 658 | 29,815 |
| sssp | delete | B | 1.60 | 620 | 9.55 | 603,341 | 38.1 | 3,085 | 1,653 |
| sssp | delete | C | 1.75 | 657 | 10.4 | 593,274 | 39.1 | 3,073 | 1,664 |
| sssp | global | A | 60,818 | 65.3 | 0.00 | 544,390 | 1.40 | 654 | 30,146 |
| sssp | global | B | 1.60 | 654 | 9.55 | 723,262 | 40.6 | 37,443 | 1,650 |
| sssp | global | C | 1.70 | 670 | 9.65 | 533,145 | 40.1 | 37,179 | 1,593 |
| sssp | local | A | 61,359 | 52.6 | 0.00 | 439,019 | 1.40 | 642 | 30,089 |
| sssp | local | B | 1.50 | 613 | 9.45 | 610,205 | 38.6 | 3,266 | 1,648 |
| sssp | local | C | 2.00 | 634 | 9.75 | 513 | 28.8 | 143 | 524 |
| sssp | mixed | A | 60,243 | 50.2 | 0.00 | 436,656 | 1.40 | 640 | 29,855 |
| sssp | mixed | B | 1.55 | 642 | 25.9 | 608,179 | 40.6 | 3,139 | 1,637 |
| sssp | mixed | C | 1.70 | 661 | 34.3 | 574,530 | 38.0 | 3,108 | 1,595 |
| sssp | nonimproving | A | 83,921 | 67.4 | 0.00 | 445,823 | 1.50 | 675 | 41,866 |
| sssp | nonimproving | B | 1.60 | 660 | 8.35 | 621,208 | 40.0 | 3,142 | 1,707 |
| sssp | nonimproving | C | 1.70 | 675 | 8.60 | 22.2 | 29.5 | 0.35 | 410 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 60 | 34,345.0 [34,336.9–34,431.6] | 45,196.5 [45,094.8–46,697.5] | 21,521.1 [21,445.4–21,823.8] | 1.60× | 2.10× | 5,982.2 | 313,649.0 | 20 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### Logical sharing with the baseline (retain family, first three branches of every cohort)

Share of a branch's persistent objects that are the very same allocation as in the baseline version (pointer identity), so they are stored once. Method A copies everything. Index leaves are the shortest-path label trie: B builds a new one for every branch, C shares all labels that did not change.

| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets (median / min) | index leaves (median / min) |
|---|---|---|---|---|---|---|
| sssp | ring | B | 54 | 99.4% / 99.4% | 100.0% / 100.0% | 0.0% / 0.0% |
| sssp | ring | C | 54 | 99.4% / 99.4% | 100.0% / 100.0% | 98.7% / 0.0% |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 171,738 | 452,174 | 239.2 MiB | 1.1 GiB | 2.8 GiB | 183.1 MiB (10) | 21.5 KiB |
| sssp | ring | B | 5,991,512 | 695,953 | 410.2 MiB | 2.0 GiB | 2.0 GiB | 16.3 MiB (10) | 28.5 KiB |
| sssp | ring | C | 6,007,557 | 623,202 | 410.2 MiB | 2.0 GiB | 2.0 GiB | 5.2 MiB (10) | 29.0 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH target:END -->

## Python end to end, with NetworkX

`scripts/bench_python.py` replays plans exported by the harness (`chronograph-bench export`, ring
workload, `local` and `delete` cohorts) through the **installed wheel** (methods B and C) and through
`networkx` 3.7 (method D: `graph.copy()`, the edits, `single_source_dijkstra_path_length`). One
method per process, 1 warm-up + 5 measured processes, rotated order. Every process compares its
first 10 scenarios per cohort with a NetworkX recomputation on all vertices outside the timed
blocks (0 mismatches). NetworkX returns distances only, while B and C also keep predecessors for
path witnesses. On the standard profile NetworkX ran only the first 10 scenarios per cohort; the
matched comparison below uses exactly those scenarios for all three methods.

| Profile | Cohort | B (fresh index) | C (incremental) | D (NetworkX) | D/B | D/C |
|---|---|---|---|---|---|---|
| smoke (all 10 per cohort) | local | 123 µs | 19.3 µs | 4.22 ms | 34× | 219× |
| smoke (all 10 per cohort) | delete | 128 µs | 134 µs | 4.22 ms | 33× | 31× |
| standard (first 10 per cohort) | local | 10.5 ms | 0.17 ms | 450 ms | 43× | 2,610× |
| standard (first 10 per cohort) | delete | 10.5 ms | 10.6 ms | 463 ms | 44× | 44× |

Medians of branch→probe per scenario (branch, edits, commit, index, 64 probes) over the measured
processes. These are measurements of this workload on this machine, not a general ranking of the
two libraries: NetworkX is a general-purpose pure-Python library and copies the whole graph per
scenario here because it has no cheap branching.

### Python end-to-end — `python-standard-20261220` (standard, workload ring)

- 3.13.17 on Windows-11-10.0.26300-SP0; 1 warm-up + 5 measured processes per method; scenario limits {'B': None, 'C': None, 'D': 10}; each process verified its first 10 scenarios per cohort against NetworkX on all vertices (outside timing).

| Method | ingest ms | first index ms |
|---|---|---|
| B | 141.7 | 11.2 |
| C | 145.2 | 11.7 |
| D | 266.0 | 132.5 |

| Cohort | Method | scenarios | branch→probe median µs | p95 µs | index median µs | modes |
|---|---|---|---|---|---|---|
| delete | B | 500 | 10,567.2 | 12,344.4 | 10,391.6 | build 500 |
| delete | C | 500 | 10,720.1 | 12,624.8 | 10,536.2 | rebuild 500 |
| delete | D | 50 | 463,258.5 | 559,377.7 | 150,067.8 | n/a 50 |
| local | B | 500 | 10,451.9 | 12,190.3 | 10,283.8 | build 500 |
| local | C | 500 | 156.2 | 256.1 | 37.8 | incremental 500 |
| local | D | 50 | 449,588.3 | 483,348.0 | 147,605.4 | n/a 50 |

### Python end-to-end — `python-smoke-20261220` (smoke, workload ring)

- 3.13.17 on Windows-11-10.0.26300-SP0; 1 warm-up + 5 measured processes per method; scenario limits {'B': None, 'C': None, 'D': None}; each process verified its first 10 scenarios per cohort against NetworkX on all vertices (outside timing).

| Method | ingest ms | first index ms |
|---|---|---|
| B | 2.0 | 0.2 |
| C | 2.1 | 0.1 |
| D | 3.2 | 1.8 |

| Cohort | Method | scenarios | branch→probe median µs | p95 µs | index median µs | modes |
|---|---|---|---|---|---|---|
| delete | B | 50 | 128.4 | 151.7 | 109.3 | build 50 |
| delete | C | 50 | 134.4 | 212.7 | 114.8 | rebuild 50 |
| delete | D | 50 | 4,219.8 | 5,854.0 | 1,385.1 | n/a 50 |
| local | B | 50 | 123.3 | 140.4 | 105.0 | build 50 |
| local | C | 50 | 19.3 | 25.8 | 2.1 | incremental 50 |
| local | D | 50 | 4,218.9 | 4,633.3 | 1,391.7 | n/a 50 |

<!-- BENCH smoke:START -->
### Run `verify-smoke-full-20261220T133818Z` — profile `smoke`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml).
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 250/250 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 11.60 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 10.31 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 2.07 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 8.03 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 25.38 over 50 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 22.0 KiB vs A 109.2 KiB (79.9% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 13.1 KiB vs A 110.6 KiB (88.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 18.7 KiB vs A 111.4 KiB (83.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 22.7 KiB vs A 112.7 KiB (79.8% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 19.4 KiB vs A 111.0 KiB (82.5% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.350% / 89.800% | 123 [120–127] | 112 [111–115] | 8.60 [8.05–13.1] | 133 (50) | incremental 50 | 13.26× | 1.08× |
| ring | delete | 0.800% / 2.400% | 122 [118–129] | 111 [110–117] | 115 [113–166] | 179 (50) | rebuild 50 | 0.96× | 1.09× |
| ring | global | 94.550% / 96.100% | 126 [122–129] | 118 [116–127] | 153 [149–268] | 272 (50) | incremental 50 | 0.78× | 1.06× |
| ring | local | 0.600% / 0.700% | 124 [123–127] | 115 [114–117] | 9.75 [9.40–15.8] | 24.2 (50) | incremental 50 | 11.60× | 1.08× |
| ring | mixed | 0.150% / 6.300% | 120 [118–124] | 116 [113–185] | 114 [113–163] | 196 (50) | incremental 15, rebuild 35 | 1.00× | 1.04× |
| ring | nonimproving | 0.000% / 0.000% | 127 [121–198] | 122 [116–130] | 9.35 [8.75–23.4] | 34.1 (50) | incremental 50 | 11.13× | 1.04× |
| grid | decrease | 0.200% / 36.300% | 152 [109–188] | 96.2 [92.5–126] | 7.25 [6.90–12.4] | 49.1 (50) | incremental 50 | 13.39× | 1.39× |
| grid | delete | 1.500% / 62.700% | 141 [105–164] | 96.2 [94.7–103] | 101 [97.0–146] | 147 (50) | rebuild 50 | 0.97× | 1.39× |
| grid | global | 98.400% / 99.300% | 116 [111–166] | 103 [100–143] | 167 [162–213] | 258 (50) | incremental 50 | 0.63× | 1.12× |
| grid | local | 0.650% / 0.900% | 115 [110–140] | 99.7 [96.3–127] | 9.70 [8.65–15.7] | 17.5 (50) | incremental 50 | 10.31× | 1.12× |
| grid | mixed | 0.200% / 13.500% | 140 [108–159] | 98.4 [95.6–103] | 107 [99.3–145] | 149 (50) | incremental 20, rebuild 30 | 0.95× | 1.17× |
| grid | nonimproving | 0.000% / 0.000% | 118 [110–145] | 105 [98.3–133] | 8.55 [8.45–13.4] | 24.6 (50) | incremental 50 | 11.98× | 1.15× |
| components | decrease | 0.000% / 0.400% | 47.2 [44.6–56.3] | 14.0 [13.2–21.6] | 7.25 [6.80–10.7] | 11.1 (50) | incremental 50 | 2.04× | 3.21× |
| components | delete | 0.250% / 1.700% | 49.5 [45.5–56.1] | 16.1 [15.1–24.7] | 17.6 [17.2–25.6] | 31.8 (50) | rebuild 50 | 0.91× | 2.85× |
| components | global | 4.500% / 4.500% | 50.5 [48.3–55.9] | 15.8 [13.3–21.9] | 12.3 [12.1–18.8] | 19.5 (50) | incremental 50 | 1.23× | 3.14× |
| components | local | 0.700% / 0.800% | 50.6 [49.5–57.2] | 16.4 [15.6–17.9] | 8.00 [7.30–11.6] | 12.4 (50) | incremental 50 | 2.07× | 3.09× |
| components | mixed | 0.200% / 0.200% | 50.5 [46.1–53.4] | 18.2 [17.2–28.2] | 9.70 [9.10–13.7] | 29.9 (50) | incremental 35, rebuild 15 | 1.81× | 2.59× |
| components | nonimproving | 0.000% / 0.000% | 52.9 [49.6–57.1] | 15.2 [14.7–19.4] | 8.20 [7.95–12.2] | 26.3 (50) | incremental 50 | 1.75× | 3.19× |
| hub | decrease | 0.100% / 0.300% | 91.9 [89.0–136] | 82.0 [76.7–118] | 8.70 [8.60–9.45] | 13.0 (50) | incremental 50 | 9.58× | 1.17× |
| hub | delete | 0.200% / 0.300% | 94.5 [91.5–134] | 86.2 [79.3–131] | 87.5 [81.8–98.7] | 142 (50) | rebuild 50 | 0.98× | 1.11× |
| hub | global | 0.150% / 0.200% | 110 [102–153] | 85.2 [80.3–135] | 9.40 [8.95–9.60] | 11.4 (50) | incremental 50 | 9.13× | 1.25× |
| hub | local | 0.500% / 0.500% | 112 [105–143] | 85.2 [81.2–106] | 10.9 [10.2–11.3] | 15.5 (50) | incremental 50 | 8.03× | 1.22× |
| hub | mixed | 0.150% / 0.300% | 96.2 [88.7–123] | 85.0 [80.0–131] | 86.0 [80.6–89.0] | 111 (50) | incremental 15, rebuild 35 | 1.24× | 1.17× |
| hub | nonimproving | 0.000% / 0.000% | 101 [98.8–119] | 81.3 [75.1–129] | 8.65 [8.55–9.00] | 26.8 (50) | incremental 50 | 9.50× | 1.25× |
| chain | decrease | 80.700% / 99.300% | 179 [165–240] | 160 [157–252] | 150 [145–222] | 294 (50) | incremental 50 | 1.04× | 1.07× |
| chain | delete | 69.500% / 92.900% | 170 [165–172] | 162 [158–181] | 172 [159–251] | 262 (50) | rebuild 50 | 0.95× | 1.04× |
| chain | global | 99.650% / 99.800% | 184 [167–243] | 163 [158–252] | 98.7 [97.0–162] | 266 (50) | incremental 50 | 1.60× | 1.07× |
| chain | local | 0.200% / 0.200% | 168 [165–186] | 160 [155–168] | 6.45 [5.50–7.20] | 13.5 (50) | incremental 50 | 25.38× | 1.05× |
| chain | mixed | 0.200% / 91.400% | 168 [162–176] | 163 [158–246] | 41.1 [39.4–46.6] | 173 (50) | incremental 35, rebuild 15 | 6.45× | 1.04× |
| chain | nonimproving | 0.000% / 0.000% | 171 [167–280] | 169 [165–262] | 9.25 [9.10–9.70] | 27.0 (50) | incremental 50 | 18.91× | 1.01× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 110 [80.5–114] | 30.0 [27.1–34.3] | 30.6 [29.1–33.1] | 50.7 (50) | rebuild 50 | 0.98× | 3.23× |
| ring | insert | n/a | 111 [84.4–117] | 38.2 [36.8–44.0] | 9.50 [9.00–9.70] | 25.4 (50) | incremental 50 | 4.09× | 2.82× |
| grid | delete | n/a | 98.9 [60.8–120] | 26.6 [24.1–46.9] | 28.4 [26.7–31.1] | 45.9 (50) | rebuild 50 | 0.94× | 2.66× |
| grid | insert | n/a | 70.7 [67.7–130] | 34.0 [32.4–35.0] | 8.95 [8.70–9.25] | 21.9 (50) | incremental 50 | 3.71× | 2.13× |
| components | delete | n/a | 69.8 [65.5–83.3] | 31.9 [26.1–45.4] | 32.0 [26.6–40.2] | 64.1 (50) | rebuild 50 | 0.93× | 2.26× |
| components | insert | n/a | 84.7 [77.3–103] | 34.5 [33.7–36.3] | 10.7 [9.95–22.2] | 29.0 (50) | incremental 50 | 3.23× | 2.42× |
| hub | delete | n/a | 63.1 [59.7–74.8] | 25.2 [23.1–43.5] | 28.2 [25.4–45.8] | 59.6 (50) | rebuild 50 | 0.87× | 2.47× |
| hub | insert | n/a | 65.4 [63.1–75.8] | 26.9 [25.6–42.2] | 9.35 [8.95–15.7] | 23.2 (50) | incremental 50 | 2.79× | 2.42× |
| chain | delete | n/a | 71.0 [65.5–103] | 31.1 [28.0–48.9] | 29.1 [28.1–51.3] | 54.4 (50) | rebuild 50 | 0.98× | 2.34× |
| chain | insert | n/a | 80.5 [72.5–115] | 37.9 [36.5–55.4] | 9.35 [9.05–14.8] | 26.9 (50) | incremental 50 | 3.91× | 2.11× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / grid / global: B/C = 0.63× (50 pairs)
- sssp / ring / global: B/C = 0.78× (50 pairs)
- conn / hub / delete: B/C = 0.87× (50 pairs)
- sssp / components / delete: B/C = 0.91× (50 pairs)
- conn / components / delete: B/C = 0.93× (50 pairs)
- conn / grid / delete: B/C = 0.94× (50 pairs)
- sssp / grid / mixed: B/C = 0.95× (50 pairs)
- sssp / chain / delete: B/C = 0.95× (50 pairs)
- sssp / ring / delete: B/C = 0.96× (50 pairs)
- sssp / grid / delete: B/C = 0.97× (50 pairs)
- conn / chain / delete: B/C = 0.98× (50 pairs)
- conn / ring / delete: B/C = 0.98× (50 pairs)
- sssp / hub / delete: B/C = 0.98× (50 pairs)
- sssp / ring / mixed: B/C = 1.00× (50 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 75.6 | 0.30 | 0.00 | 28.2 | 0.10 | 0.30 | 42.5 |
| conn | delete | B | 0.10 | 4.95 | 0.60 | 22.1 | 2.80 | 0.00 | 3.90 |
| conn | delete | C | 0.10 | 5.05 | 0.60 | 21.9 | 2.80 | 0.00 | 3.95 |
| conn | insert | A | 75.8 | 2.50 | 0.00 | 30.3 | 0.10 | 0.30 | 44.2 |
| conn | insert | B | 0.10 | 5.40 | 0.60 | 29.3 | 2.80 | 0.00 | 4.20 |
| conn | insert | C | 0.10 | 5.35 | 0.70 | 0.50 | 2.75 | 0.00 | 3.30 |
| sssp | decrease | A | 44.3 | 0.20 | 0.00 | 78.2 | 0.10 | 0.30 | 22.8 |
| sssp | decrease | B | 0.10 | 4.50 | 0.50 | 106 | 1.70 | 2.30 | 3.60 |
| sssp | decrease | C | 0.10 | 4.65 | 0.50 | 1.60 | 1.70 | 0.50 | 3.00 |
| sssp | delete | A | 43.8 | 0.10 | 0.00 | 77.3 | 0.10 | 0.20 | 22.8 |
| sssp | delete | B | 0.10 | 4.70 | 0.50 | 104 | 1.70 | 2.70 | 3.70 |
| sssp | delete | C | 0.10 | 4.95 | 0.60 | 109 | 1.80 | 3.00 | 3.80 |
| sssp | global | A | 44.9 | 0.70 | 0.00 | 79.0 | 0.10 | 0.30 | 23.0 |
| sssp | global | B | 0.10 | 5.60 | 0.60 | 110 | 1.75 | 22.5 | 4.20 |
| sssp | global | C | 0.10 | 5.90 | 0.60 | 147 | 1.80 | 26.6 | 4.20 |
| sssp | local | A | 45.5 | 0.40 | 0.00 | 76.7 | 0.10 | 0.30 | 23.4 |
| sssp | local | B | 0.10 | 5.35 | 0.70 | 107 | 1.75 | 2.80 | 3.80 |
| sssp | local | C | 0.10 | 5.35 | 0.70 | 2.20 | 1.70 | 1.10 | 3.10 |
| sssp | mixed | A | 43.2 | 0.40 | 0.00 | 77.5 | 0.10 | 0.25 | 21.6 |
| sssp | mixed | B | 0.10 | 5.60 | 1.80 | 107 | 1.70 | 2.30 | 4.10 |
| sssp | mixed | C | 0.10 | 5.50 | 1.65 | 106 | 1.80 | 2.30 | 3.70 |
| sssp | nonimproving | A | 46.2 | 0.90 | 0.00 | 78.8 | 0.10 | 0.30 | 23.1 |
| sssp | nonimproving | B | 0.10 | 5.95 | 0.80 | 113 | 1.80 | 2.20 | 4.50 |
| sssp | nonimproving | C | 0.10 | 6.60 | 1.15 | 1.30 | 1.90 | 0.10 | 3.90 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 60 | 9.3 [9.0–10.1] | 9.5 [9.2–11.0] | 6.2 [6.1–9.1] | 1.51× | 1.54× | 1.4 | 73.7 | 19 scenarios |
| sssp | grid | 60 | 10.4 [8.5–11.7] | 8.3 [8.2–9.9] | 5.9 [5.8–7.4] | 1.76× | 1.42× | 1.3 | 96.0 | 14 scenarios |
| sssp | components | 60 | 4.5 [4.4–5.1] | 2.7 [2.6–3.5] | 2.3 [2.3–3.4] | 1.97× | 1.17× | 1.3 | 57.9 | 22 scenarios |
| sssp | hub | 60 | 8.1 [8.0–10.7] | 8.2 [6.8–10.4] | 3.7 [3.6–4.1] | 2.16× | 2.19× | 1.3 | 94.1 | 14 scenarios |
| sssp | chain | 60 | 12.7 [11.9–15.5] | 13.4 [12.1–14.5] | 8.1 [7.6–9.9] | 1.57× | 1.65× | 1.3 | 98.7 | 14 scenarios |
| conn | ring | 20 | 3.7 [2.6–3.8] | 2.1 [2.0–3.2] | 1.8 [1.7–2.0] | 2.09× | 1.19× | 0.9 | 140.0 | 7 scenarios |
| conn | grid | 20 | 2.6 [2.0–3.8] | 1.7 [1.5–2.3] | 1.4 [1.4–1.4] | 1.83× | 1.19× | 0.7 | 95.0 | 8 scenarios |
| conn | components | 20 | 2.4 [2.3–2.7] | 2.0 [1.9–2.2] | 1.9 [1.6–1.9] | 1.28× | 1.08× | 1.0 | 76.1 | 13 scenarios |
| conn | hub | 20 | 2.0 [2.0–2.4] | 1.8 [1.7–2.7] | 1.8 [1.5–2.0] | 1.13× | 0.98× | 0.9 | 67.1 | 14 scenarios |
| conn | chain | 20 | 2.4 [2.4–3.6] | 2.0 [2.0–2.7] | 1.8 [1.7–2.7] | 1.33× | 1.12× | 1.0 | 84.3 | 13 scenarios |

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
| sssp | ring | A | 106 | 84.7 | 133.9 KiB | 5.6 MiB | 6.6 MiB | 111.0 KiB (10) | 21.5 KiB |
| sssp | ring | B | 1,383 | 143 | 375.3 KiB | 6.2 MiB | 6.2 MiB | 28.5 KiB (10) | 28.5 KiB |
| sssp | ring | C | 1,397 | 151 | 375.3 KiB | 6.2 MiB | 6.2 MiB | 19.4 KiB (10) | 29.0 KiB |
| sssp | grid | A | 105 | 71.7 | 134.1 KiB | 5.4 MiB | 6.6 MiB | 111.4 KiB (10) | 21.5 KiB |
| sssp | grid | B | 1,391 | 136 | 375.6 KiB | 6.2 MiB | 6.4 MiB | 28.9 KiB (10) | 28.5 KiB |
| sssp | grid | C | 1,338 | 131 | 375.6 KiB | 6.1 MiB | 6.3 MiB | 18.7 KiB (10) | 29.0 KiB |
| sssp | components | A | 110 | 11.9 | 133.0 KiB | 5.5 MiB | 6.6 MiB | 110.6 KiB (10) | 21.5 KiB |
| sssp | components | B | 1,354 | 39.6 | 360.2 KiB | 6.0 MiB | 6.0 MiB | 14.1 KiB (10) | 28.5 KiB |
| sssp | components | C | 1,347 | 36.8 | 360.2 KiB | 6.0 MiB | 6.1 MiB | 13.1 KiB (10) | 29.0 KiB |
| sssp | hub | A | 90.1 | 60.3 | 142.2 KiB | 5.8 MiB | 6.9 MiB | 112.7 KiB (10) | 21.5 KiB |
| sssp | hub | B | 1,358 | 105 | 376.5 KiB | 6.2 MiB | 6.5 MiB | 37.8 KiB (10) | 28.5 KiB |
| sssp | hub | C | 1,336 | 108 | 376.5 KiB | 6.3 MiB | 6.4 MiB | 22.7 KiB (10) | 29.0 KiB |
| sssp | chain | A | 101 | 132 | 132.3 KiB | 5.5 MiB | 6.6 MiB | 109.2 KiB (10) | 21.5 KiB |
| sssp | chain | B | 1,417 | 195 | 372.8 KiB | 6.0 MiB | 6.4 MiB | 28.0 KiB (10) | 28.5 KiB |
| sssp | chain | C | 1,325 | 195 | 372.8 KiB | 6.1 MiB | 6.4 MiB | 22.0 KiB (10) | 29.0 KiB |
| conn | ring | A | 322 | 41.7 | 240.0 KiB | 5.7 MiB | 7.5 MiB | 185.0 KiB (10) | 21.3 KiB |
| conn | ring | B | 1,252 | 49.3 | 345.8 KiB | 5.9 MiB | 5.9 MiB | 21.7 KiB (10) | 23.8 KiB |
| conn | ring | C | 1,203 | 45.7 | 345.8 KiB | 5.9 MiB | 6.0 MiB | 17.3 KiB (10) | 24.3 KiB |
| conn | grid | A | 140 | 27.8 | 149.6 KiB | 5.3 MiB | 6.6 MiB | 124.4 KiB (10) | 21.3 KiB |
| conn | grid | B | 926 | 44.6 | 300.6 KiB | 5.5 MiB | 5.6 MiB | 21.1 KiB (10) | 23.8 KiB |
| conn | grid | C | 874 | 43.1 | 300.6 KiB | 5.6 MiB | 5.6 MiB | 16.8 KiB (10) | 24.3 KiB |
| conn | components | A | 196 | 26.4 | 234.4 KiB | 5.6 MiB | 7.5 MiB | 180.4 KiB (10) | 21.3 KiB |
| conn | components | B | 1,172 | 42.1 | 342.3 KiB | 5.9 MiB | 5.9 MiB | 21.2 KiB (10) | 23.8 KiB |
| conn | components | C | 1,163 | 43.2 | 342.3 KiB | 5.9 MiB | 5.9 MiB | 17.8 KiB (10) | 24.3 KiB |
| conn | hub | A | 179 | 20.3 | 203.6 KiB | 5.5 MiB | 7.1 MiB | 158.0 KiB (10) | 21.3 KiB |
| conn | hub | B | 1,065 | 40.9 | 325.7 KiB | 5.8 MiB | 5.9 MiB | 24.2 KiB (10) | 23.8 KiB |
| conn | hub | C | 1,047 | 40.5 | 325.7 KiB | 5.8 MiB | 5.9 MiB | 19.8 KiB (10) | 24.3 KiB |
| conn | chain | A | 236 | 31.1 | 235.7 KiB | 5.6 MiB | 7.5 MiB | 181.6 KiB (10) | 21.3 KiB |
| conn | chain | B | 1,204 | 45.6 | 343.3 KiB | 5.9 MiB | 5.9 MiB | 21.3 KiB (10) | 23.8 KiB |
| conn | chain | C | 1,227 | 47.0 | 343.3 KiB | 5.9 MiB | 5.9 MiB | 17.0 KiB (10) | 24.3 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH smoke:END -->

## Reproduce

```bash
python scripts/bench.py --profile smoke --run-id my-smoke && python scripts/bench_report.py build/bench/my-smoke
python scripts/bench.py --profile standard --run-id my-standard && python scripts/bench_report.py build/bench/my-standard
python scripts/bench_report.py build/bench/my-standard --compare build/bench/<earlier-standard-run>
python scripts/verify.py --profile bench          # smoke + standard with reports
# Python end to end (installed wheel + networkx==3.7 in the same environment):
python scripts/bench_python.py --driver --profile smoke --methods B,C,D --reps 5
python scripts/bench_python.py --driver --profile standard --methods B,C,D --reps 5 --nx-limit 10
# Stretch profile, reduced as reported above:
python scripts/bench.py --profile target --workloads ring --kinds sssp --scenarios 10 --reps 3 --warmup 1
```

PowerShell: use `python scripts\bench.py ...` and `build\bench\...` paths. The runs quoted on this
page are `smoke-pilot` (before the kernel optimization), `verify-smoke-full-20261220T133818Z`,
`standard-20261220` (before), `standard-20261220-opt`, `python-smoke-20261220`,
`python-standard-20261220` and `target-20261220`, all under the ignored `build/bench/`.
