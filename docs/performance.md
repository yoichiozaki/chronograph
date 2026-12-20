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
Standard results are inserted here by `scripts/bench_report.py --update-docs`.
<!-- BENCH standard:END -->

<!-- BENCH smoke:START -->
### Run `smoke-pilot` — profile `smoke`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (Cargo.toml [profile.release]).
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 250/250 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 17.20 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 14.74 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 2.56 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 11.57 over 50 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 45.88 over 50 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 22.0 KiB vs A 109.2 KiB (79.9% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 13.0 KiB vs A 110.6 KiB (88.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 18.7 KiB vs A 111.4 KiB (83.2% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 22.7 KiB vs A 112.7 KiB (79.8% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 19.4 KiB vs A 111.0 KiB (82.5% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.350% / 89.800% | 119 [117–125] | 159 [157–160] | 7.75 [7.55–9.95] | 155 (50) | incremental 50 | 20.72× | 0.76× |
| ring | delete | 0.800% / 2.400% | 121 [117–128] | 160 [154–161] | 155 [154–160] | 170 (50) | rebuild 50 | 1.01× | 0.77× |
| ring | global | 94.550% / 96.100% | 127 [119–171] | 162 [160–166] | 189 [180–191] | 203 (50) | incremental 50 | 0.89× | 0.78× |
| ring | local | 0.600% / 0.700% | 124 [119–168] | 157 [155–165] | 9.25 [8.80–10.2] | 12.1 (50) | incremental 50 | 17.20× | 0.78× |
| ring | mixed | 0.150% / 6.300% | 119 [114–124] | 158 [155–170] | 158 [155–160] | 167 (50) | incremental 15, rebuild 35 | 1.04× | 0.74× |
| ring | nonimproving | 0.000% / 0.000% | 131 [120–167] | 166 [162–167] | 8.80 [8.30–9.55] | 26.8 (50) | incremental 50 | 18.39× | 0.78× |
| grid | decrease | 0.200% / 36.300% | 122 [119–142] | 136 [132–179] | 7.60 [7.15–11.5] | 57.5 (50) | incremental 50 | 17.73× | 0.87× |
| grid | delete | 1.500% / 62.700% | 119 [109–124] | 140 [136–155] | 141 [136–158] | 182 (50) | rebuild 50 | 1.00× | 0.82× |
| grid | global | 98.400% / 99.300% | 116 [114–118] | 141 [138–164] | 210 [199–229] | 279 (50) | incremental 50 | 0.69× | 0.81× |
| grid | local | 0.650% / 0.900% | 116 [114–119] | 140 [137–142] | 9.60 [8.85–10.1] | 11.2 (50) | incremental 50 | 14.74× | 0.82× |
| grid | mixed | 0.200% / 13.500% | 116 [111–119] | 140 [137–144] | 141 [134–147] | 166 (50) | incremental 20, rebuild 30 | 1.01× | 0.81× |
| grid | nonimproving | 0.000% / 0.000% | 123 [118–133] | 144 [139–153] | 8.55 [8.05–9.60] | 23.9 (50) | incremental 50 | 16.73× | 0.85× |
| components | decrease | 0.000% / 0.400% | 48.0 [46.8–52.9] | 17.3 [15.6–18.2] | 7.30 [7.10–7.95] | 8.90 (50) | incremental 50 | 2.30× | 2.79× |
| components | delete | 0.250% / 1.700% | 49.9 [47.8–56.9] | 19.4 [17.7–20.6] | 21.2 [19.9–23.6] | 39.2 (50) | rebuild 50 | 0.91× | 2.62× |
| components | global | 4.500% / 4.500% | 51.0 [49.6–57.6] | 18.0 [17.0–18.5] | 13.4 [12.9–14.6] | 17.6 (50) | incremental 50 | 1.32× | 2.93× |
| components | local | 0.700% / 0.800% | 51.2 [48.9–52.3] | 20.4 [18.7–21.1] | 8.00 [7.40–8.40] | 21.0 (50) | incremental 50 | 2.56× | 2.50× |
| components | mixed | 0.200% / 0.200% | 50.0 [48.0–54.8] | 20.3 [19.7–20.4] | 9.50 [9.30–10.5] | 26.5 (50) | incremental 35, rebuild 15 | 2.07× | 2.46× |
| components | nonimproving | 0.000% / 0.000% | 50.2 [48.5–54.0] | 18.4 [17.9–20.5] | 8.10 [7.70–8.30] | 24.3 (50) | incremental 50 | 2.27× | 2.69× |
| hub | decrease | 0.100% / 0.300% | 96.2 [89.0–115] | 117 [113–118] | 9.00 [8.35–10.4] | 12.9 (50) | incremental 50 | 12.74× | 0.81× |
| hub | delete | 0.200% / 0.300% | 93.7 [91.2–97.2] | 120 [115–126] | 124 [123–133] | 161 (50) | rebuild 50 | 0.97× | 0.79× |
| hub | global | 0.150% / 0.200% | 111 [105–116] | 121 [116–205] | 9.45 [9.00–9.80] | 17.3 (50) | incremental 50 | 13.17× | 0.87× |
| hub | local | 0.500% / 0.500% | 104 [94.8–112] | 122 [121–123] | 10.6 [10.2–10.8] | 12.7 (50) | incremental 50 | 11.57× | 0.85× |
| hub | mixed | 0.150% / 0.300% | 102 [94.7–108] | 120 [117–124] | 124 [121–124] | 138 (50) | incremental 15, rebuild 35 | 0.99× | 0.82× |
| hub | nonimproving | 0.000% / 0.000% | 97.2 [94.8–101] | 124 [118–126] | 8.25 [8.15–9.45] | 23.2 (50) | incremental 50 | 14.43× | 0.80× |
| chain | decrease | 80.700% / 99.300% | 168 [161–171] | 247 [240–249] | 186 [180–200] | 322 (50) | incremental 50 | 1.32× | 0.68× |
| chain | delete | 69.500% / 92.900% | 170 [166–171] | 245 [236–248] | 246 [237–249] | 266 (50) | rebuild 50 | 0.99× | 0.68× |
| chain | global | 99.650% / 99.800% | 169 [168–174] | 250 [242–258] | 108 [103–119] | 290 (50) | incremental 50 | 2.33× | 0.69× |
| chain | local | 0.200% / 0.200% | 165 [163–170] | 242 [238–247] | 5.35 [5.10–5.90] | 7.70 (50) | incremental 50 | 45.88× | 0.69× |
| chain | mixed | 0.200% / 91.400% | 167 [162–172] | 250 [236–252] | 43.3 [42.8–43.9] | 258 (50) | incremental 35, rebuild 15 | 12.97× | 0.69× |
| chain | nonimproving | 0.000% / 0.000% | 174 [170–196] | 249 [246–270] | 8.75 [8.25–9.00] | 26.5 (50) | incremental 50 | 29.11× | 0.70× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 73.2 [71.9–78.7] | 28.2 [27.2–31.1] | 30.8 [29.1–38.0] | 50.3 (50) | rebuild 50 | 0.89× | 2.58× |
| ring | insert | n/a | 83.2 [77.6–99.0] | 37.5 [36.4–39.1] | 9.25 [8.95–11.9] | 25.0 (50) | incremental 50 | 3.99× | 2.22× |
| grid | delete | n/a | 62.0 [59.9–68.2] | 25.2 [22.9–30.4] | 25.1 [24.2–31.9] | 40.9 (50) | rebuild 50 | 0.92× | 2.48× |
| grid | insert | n/a | 72.5 [67.2–83.5] | 33.3 [32.5–34.3] | 8.90 [8.80–8.95] | 21.5 (50) | incremental 50 | 3.68× | 2.10× |
| components | delete | n/a | 69.9 [62.8–73.3] | 25.4 [24.4–27.4] | 35.9 [26.3–50.9] | 73.1 (50) | rebuild 50 | 0.81× | 2.63× |
| components | insert | n/a | 85.5 [76.4–94.5] | 37.2 [34.6–38.1] | 11.4 [10.1–15.2] | 32.3 (50) | incremental 50 | 3.26× | 2.34× |
| hub | delete | n/a | 61.9 [59.8–65.8] | 24.1 [23.9–30.2] | 26.8 [26.1–29.1] | 39.5 (50) | rebuild 50 | 0.89× | 2.48× |
| hub | insert | n/a | 63.8 [61.5–67.3] | 25.7 [24.6–28.2] | 9.15 [9.00–15.6] | 24.4 (50) | incremental 50 | 2.81× | 2.44× |
| chain | delete | n/a | 72.1 [65.3–111] | 27.7 [27.4–28.6] | 30.4 [27.8–33.4] | 44.8 (50) | rebuild 50 | 0.94× | 2.68× |
| chain | insert | n/a | 77.0 [74.5–139] | 35.8 [34.9–39.3] | 8.75 [8.40–10.1] | 24.3 (50) | incremental 50 | 4.06× | 2.54× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / grid / global: B/C = 0.69× (50 pairs)
- conn / components / delete: B/C = 0.81× (50 pairs)
- sssp / ring / global: B/C = 0.89× (50 pairs)
- conn / hub / delete: B/C = 0.89× (50 pairs)
- conn / ring / delete: B/C = 0.89× (50 pairs)
- sssp / components / delete: B/C = 0.91× (50 pairs)
- conn / grid / delete: B/C = 0.92× (50 pairs)
- conn / chain / delete: B/C = 0.94× (50 pairs)
- sssp / hub / delete: B/C = 0.97× (50 pairs)
- sssp / chain / delete: B/C = 0.99× (50 pairs)
- sssp / hub / mixed: B/C = 0.99× (50 pairs)
- sssp / grid / delete: B/C = 1.00× (50 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 55.8 | 0.20 | 0.00 | 16.9 | 0.10 | 0.20 | 25.6 |
| conn | delete | B | 0.10 | 4.80 | 0.50 | 20.4 | 2.80 | 0.00 | 3.80 |
| conn | delete | C | 0.10 | 4.90 | 0.60 | 22.8 | 2.80 | 0.00 | 3.90 |
| conn | insert | A | 58.1 | 1.55 | 0.00 | 22.9 | 0.10 | 0.20 | 27.4 |
| conn | insert | B | 0.10 | 5.50 | 0.70 | 28.6 | 2.80 | 0.00 | 4.20 |
| conn | insert | C | 0.10 | 5.25 | 0.65 | 0.50 | 2.80 | 0.00 | 3.30 |
| sssp | decrease | A | 42.9 | 0.10 | 0.00 | 77.6 | 0.00 | 0.20 | 22.1 |
| sssp | decrease | B | 0.10 | 4.60 | 0.50 | 151 | 1.80 | 2.65 | 3.65 |
| sssp | decrease | C | 0.10 | 4.50 | 0.55 | 1.45 | 1.70 | 0.50 | 2.90 |
| sssp | delete | A | 42.9 | 0.10 | 0.00 | 76.9 | 0.10 | 0.20 | 21.9 |
| sssp | delete | B | 0.10 | 4.80 | 0.60 | 150 | 1.85 | 2.75 | 3.60 |
| sssp | delete | C | 0.10 | 4.45 | 0.60 | 150 | 1.70 | 2.80 | 3.65 |
| sssp | global | A | 45.4 | 0.70 | 0.00 | 82.0 | 0.10 | 0.30 | 22.2 |
| sssp | global | B | 0.10 | 5.35 | 0.60 | 155 | 1.70 | 20.6 | 4.10 |
| sssp | global | C | 0.10 | 5.30 | 0.60 | 178 | 1.70 | 19.7 | 4.10 |
| sssp | local | A | 46.8 | 0.55 | 0.00 | 79.0 | 0.10 | 0.40 | 25.5 |
| sssp | local | B | 0.10 | 4.90 | 0.60 | 152 | 1.70 | 2.70 | 3.60 |
| sssp | local | C | 0.10 | 4.75 | 0.60 | 2.00 | 1.70 | 0.90 | 3.10 |
| sssp | mixed | A | 42.8 | 0.40 | 0.00 | 77.2 | 0.05 | 0.25 | 22.1 |
| sssp | mixed | B | 0.10 | 5.65 | 1.50 | 151 | 1.70 | 2.30 | 3.80 |
| sssp | mixed | C | 0.10 | 5.00 | 1.30 | 150 | 1.70 | 2.30 | 3.55 |
| sssp | nonimproving | A | 47.6 | 0.80 | 0.00 | 80.7 | 0.10 | 0.30 | 24.1 |
| sssp | nonimproving | B | 0.10 | 5.65 | 0.90 | 157 | 1.80 | 2.20 | 4.50 |
| sssp | nonimproving | C | 0.10 | 5.50 | 0.80 | 0.70 | 1.70 | 0.10 | 3.40 |

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 112 | 90.5 | 133.9 KiB | 5.6 MiB | 6.6 MiB | 111.0 KiB (10) | 21.5 KiB |
| sssp | ring | B | 1,404 | 177 | 371.3 KiB | 6.2 MiB | 6.4 MiB | 28.5 KiB (10) | 28.5 KiB |
| sssp | ring | C | 1,347 | 175 | 371.3 KiB | 5.9 MiB | 6.4 MiB | 19.4 KiB (10) | 29.0 KiB |
| sssp | grid | A | 107 | 70.8 | 134.1 KiB | 5.5 MiB | 6.6 MiB | 111.4 KiB (10) | 21.5 KiB |
| sssp | grid | B | 1,399 | 161 | 371.7 KiB | 6.1 MiB | 6.4 MiB | 28.9 KiB (10) | 28.5 KiB |
| sssp | grid | C | 1,351 | 157 | 371.7 KiB | 6.1 MiB | 6.4 MiB | 18.7 KiB (10) | 29.0 KiB |
| sssp | components | A | 108 | 12.6 | 133.0 KiB | 5.4 MiB | 6.6 MiB | 110.6 KiB (10) | 21.5 KiB |
| sssp | components | B | 1,312 | 30.4 | 356.3 KiB | 6.0 MiB | 6.1 MiB | 14.1 KiB (10) | 28.5 KiB |
| sssp | components | C | 1,301 | 30.2 | 356.3 KiB | 6.0 MiB | 6.1 MiB | 13.0 KiB (10) | 29.0 KiB |
| sssp | hub | A | 95.3 | 59.8 | 142.2 KiB | 5.8 MiB | 7.0 MiB | 112.7 KiB (10) | 21.5 KiB |
| sssp | hub | B | 1,304 | 141 | 372.6 KiB | 6.1 MiB | 6.4 MiB | 37.8 KiB (10) | 28.5 KiB |
| sssp | hub | C | 1,283 | 141 | 372.6 KiB | 6.2 MiB | 6.3 MiB | 22.7 KiB (10) | 29.0 KiB |
| sssp | chain | A | 103 | 134 | 132.3 KiB | 5.5 MiB | 6.6 MiB | 109.2 KiB (10) | 21.5 KiB |
| sssp | chain | B | 1,262 | 273 | 368.9 KiB | 6.3 MiB | 6.4 MiB | 28.0 KiB (10) | 28.5 KiB |
| sssp | chain | C | 1,326 | 266 | 368.9 KiB | 6.3 MiB | 6.5 MiB | 22.0 KiB (10) | 29.0 KiB |
| conn | ring | A | 229 | 29.2 | 240.0 KiB | 5.7 MiB | 7.5 MiB | 185.0 KiB (10) | 21.3 KiB |
| conn | ring | B | 1,170 | 45.1 | 345.8 KiB | 5.9 MiB | 5.9 MiB | 21.6 KiB (10) | 23.8 KiB |
| conn | ring | C | 1,194 | 45.3 | 345.8 KiB | 5.9 MiB | 5.9 MiB | 17.3 KiB (10) | 24.3 KiB |
| conn | grid | A | 138 | 26.9 | 149.6 KiB | 5.3 MiB | 6.6 MiB | 124.4 KiB (10) | 21.3 KiB |
| conn | grid | B | 874 | 44.3 | 300.5 KiB | 5.5 MiB | 5.6 MiB | 21.1 KiB (10) | 23.8 KiB |
| conn | grid | C | 873 | 45.4 | 300.5 KiB | 5.6 MiB | 5.6 MiB | 16.7 KiB (10) | 24.3 KiB |
| conn | components | A | 194 | 26.4 | 234.4 KiB | 5.6 MiB | 7.5 MiB | 180.4 KiB (10) | 21.3 KiB |
| conn | components | B | 1,185 | 41.3 | 342.3 KiB | 5.9 MiB | 5.9 MiB | 21.2 KiB (10) | 23.8 KiB |
| conn | components | C | 1,187 | 41.1 | 342.3 KiB | 5.9 MiB | 5.9 MiB | 17.8 KiB (10) | 24.3 KiB |
| conn | hub | A | 175 | 21.0 | 203.6 KiB | 5.6 MiB | 7.1 MiB | 158.0 KiB (10) | 21.3 KiB |
| conn | hub | B | 1,054 | 38.6 | 325.7 KiB | 5.8 MiB | 5.8 MiB | 24.1 KiB (10) | 23.8 KiB |
| conn | hub | C | 1,034 | 40.6 | 325.7 KiB | 5.8 MiB | 5.9 MiB | 19.8 KiB (10) | 24.3 KiB |
| conn | chain | A | 194 | 28.7 | 235.7 KiB | 5.6 MiB | 7.5 MiB | 181.6 KiB (10) | 21.3 KiB |
| conn | chain | B | 1,178 | 45.2 | 343.2 KiB | 5.9 MiB | 5.9 MiB | 21.3 KiB (10) | 23.8 KiB |
| conn | chain | C | 1,160 | 44.3 | 343.2 KiB | 5.9 MiB | 5.9 MiB | 17.0 KiB (10) | 24.3 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

<!-- BENCH smoke:END -->

## Reproduce

```bash
python scripts/bench.py --profile smoke --run-id my-smoke && python scripts/bench_report.py build/bench/my-smoke
python scripts/bench.py --profile standard --run-id my-standard && python scripts/bench_report.py build/bench/my-standard
python scripts/verify.py --profile bench          # both, with reports
```

PowerShell: use `python scripts\bench.py ...` and `build\bench\...` paths.
