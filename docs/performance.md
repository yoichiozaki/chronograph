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
### Run `standard-20261220` — profile `standard`

- Platform: Windows-11-10.0.26300-SP0, Intel64 Family 6 Model 151 Stepping 2, GenuineIntel, 20 logical CPUs; toolchain: 1.100.1-x86_64-pc-windows-gnu (MSVC C++ build tools unavailable); MinGW binutils: C:\Users\oaz77\.choosenim\toolchains\mingw64\bin; generator seed 20261220; release profile: codegen-units=1, lto=thin, debug=line-tables-only (Cargo.toml [profile.release]).
- Processes: 360 (1 warm-up + 5 measured repetitions × methods A/B/C × workloads × families × kinds), method order rotated per repetition. Verification: `all` vertices per scenario against an independent oracle, outside timed blocks (0 mismatches required). Peak RSS: PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit).
- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + 64 probe queries.

#### Predeclared tests

| Test | Measured | Result |
|---|---|---|
| local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances) | 2500/2500 = 100.0% | PASS |
| median paired branch-to-probe B/C >= 2.0 (ring, local) | 116.54 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (grid, local) | 87.53 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (components, local) | 16.25 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (hub, local) | 139.59 over 500 pairs | PASS |
| median paired branch-to-probe B/C >= 2.0 (chain, local) | 348.02 over 500 pairs | PASS |
| retained bytes/sibling C at least 50% below A (chain) | C 734.0 KiB vs A 6.0 MiB (88.0% lower) | PASS |
| retained bytes/sibling C at least 50% below A (components) | C 99.0 KiB vs A 6.1 MiB (98.4% lower) | PASS |
| retained bytes/sibling C at least 50% below A (grid) | C 291.0 KiB vs A 6.0 MiB (95.3% lower) | PASS |
| retained bytes/sibling C at least 50% below A (hub) | C 407.4 KiB vs A 6.1 MiB (93.5% lower) | PASS |
| retained bytes/sibling C at least 50% below A (ring) | C 317.3 KiB vs A 6.1 MiB (94.9% lower) | PASS |

#### Shortest paths (directed): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | decrease | 0.118% / 21.406% | 9,734 [9,458–10,326] | 19,947 [19,544–35,822] | 169 [155–200] | 631 (500) | incremental 500 | 126.51× | 0.47× |
| ring | delete | 0.051% / 19.846% | 9,824 [9,499–10,164] | 20,526 [19,364–32,018] | 20,925 [19,933–21,443] | 23,807 (500) | rebuild 500 | 0.98× | 0.48× |
| ring | global | 71.998% / 92.692% | 10,771 [10,215–10,891] | 22,534 [21,845–24,197] | 19,979 [19,282–20,736] | 25,807 (500) | incremental 500 | 1.17× | 0.47× |
| ring | local | 0.191% / 0.314% | 10,945 [10,124–11,354] | 20,900 [19,922–21,126] | 175 [171–196] | 237 (500) | incremental 500 | 116.54× | 0.52× |
| ring | mixed | 0.077% / 2.720% | 9,722 [9,351–10,535] | 20,470 [19,370–20,534] | 19,684 [19,413–20,208] | 23,646 (500) | incremental 240, rebuild 260 | 1.13× | 0.48× |
| ring | nonimproving | 0.000% / 0.000% | 10,818 [10,534–10,924] | 20,285 [20,007–21,350] | 141 [135–150] | 191 (500) | incremental 500 | 146.25× | 0.53× |
| grid | decrease | 0.257% / 42.530% | 7,818 [7,736–8,422] | 13,909 [13,028–14,225] | 151 [147–168] | 1,762 (500) | incremental 500 | 87.25× | 0.57× |
| grid | delete | 0.080% / 70.954% | 7,420 [7,201–8,191] | 13,503 [13,037–14,625] | 13,704 [13,228–14,883] | 17,312 (500) | rebuild 500 | 0.98× | 0.55× |
| grid | global | 97.824% / 99.992% | 8,634 [8,558–8,996] | 14,400 [13,788–15,033] | 20,347 [19,594–23,300] | 25,603 (500) | incremental 500 | 0.70× | 0.59× |
| grid | local | 0.194% / 0.296% | 8,568 [8,280–9,665] | 13,880 [13,611–14,130] | 159 [152–198] | 253 (500) | incremental 500 | 87.53× | 0.63× |
| grid | mixed | 0.082% / 11.342% | 7,460 [7,325–8,113] | 13,772 [13,358–14,429] | 245 [233–254] | 15,182 (500) | incremental 260, rebuild 240 | 56.99× | 0.55× |
| grid | nonimproving | 0.000% / 0.000% | 8,562 [8,400–8,651] | 13,583 [13,165–14,088] | 127 [124–168] | 209 (500) | incremental 500 | 105.19× | 0.62× |
| components | decrease | 0.002% / 0.640% | 3,007 [2,797–3,173] | 1,669 [1,446–1,721] | 101 [93.4–119] | 153 (500) | incremental 500 | 15.57× | 1.86× |
| components | delete | 0.008% / 2.466% | 2,984 [2,855–3,168] | 1,615 [1,428–1,711] | 1,521 [1,487–1,574] | 2,038 (500) | rebuild 500 | 1.01× | 1.92× |
| components | global | 3.792% / 5.480% | 3,454 [3,270–3,777] | 1,577 [1,480–1,699] | 640 [615–673] | 892 (500) | incremental 500 | 2.52× | 2.13× |
| components | local | 0.189% / 0.298% | 3,922 [3,766–4,094] | 1,480 [1,385–1,655] | 90.6 [82.2–112] | 157 (500) | incremental 500 | 16.25× | 2.60× |
| components | mixed | 0.064% / 0.114% | 2,891 [2,872–3,040] | 1,592 [1,459–1,736] | 182 [163–218] | 1,901 (500) | incremental 255, rebuild 245 | 8.28× | 1.88× |
| components | nonimproving | 0.000% / 0.000% | 3,997 [3,918–4,075] | 1,580 [1,492–1,691] | 107 [102–120] | 175 (500) | incremental 500 | 14.58× | 2.52× |
| hub | decrease | 0.012% / 5.858% | 9,090 [9,075–10,084] | 24,934 [22,677–27,292] | 153 [145–155] | 202 (500) | incremental 500 | 163.39× | 0.38× |
| hub | delete | 0.012% / 1.822% | 9,296 [9,108–9,844] | 25,073 [23,432–26,076] | 24,832 [22,265–26,921] | 34,253 (500) | rebuild 500 | 1.02× | 0.38× |
| hub | global | 10.109% / 52.952% | 9,479 [9,181–9,565] | 24,722 [23,080–28,115] | 2,686 [2,628–3,315] | 11,886 (500) | incremental 500 | 9.33× | 0.38× |
| hub | local | 0.064% / 0.074% | 9,585 [9,349–10,023] | 25,694 [22,307–27,078] | 180 [171–196] | 240 (500) | incremental 500 | 139.59× | 0.38× |
| hub | mixed | 0.024% / 0.032% | 9,162 [9,060–10,167] | 25,297 [23,228–27,782] | 198 [186–260] | 30,746 (500) | incremental 285, rebuild 215 | 118.75× | 0.37× |
| hub | nonimproving | 0.000% / 0.000% | 10,284 [10,115–10,854] | 23,907 [23,186–27,930] | 135 [132–137] | 163 (500) | incremental 500 | 184.27× | 0.42× |
| chain | decrease | 97.282% / 99.974% | 10,155 [10,061–11,745] | 15,363 [15,319–16,221] | 27,954 [26,538–28,567] | 33,306 (500) | incremental 500 | 0.58× | 0.66× |
| chain | delete | 90.654% / 99.956% | 10,279 [10,058–10,576] | 15,389 [15,240–15,636] | 15,360 [15,181–15,785] | 17,796 (500) | rebuild 500 | 1.00× | 0.66× |
| chain | global | 99.674% / 99.996% | 10,677 [10,439–12,136] | 16,231 [15,496–16,657] | 30,394 [29,608–31,963] | 37,550 (500) | incremental 500 | 0.52× | 0.67× |
| chain | local | 0.032% / 0.032% | 11,071 [10,757–12,029] | 15,251 [14,914–17,604] | 45.9 [43.4–47.3] | 64.6 (500) | incremental 500 | 348.02× | 0.71× |
| chain | mixed | 38.222% / 98.948% | 10,350 [9,944–11,431] | 15,393 [15,341–15,690] | 7,417 [6,864–8,490] | 18,203 (500) | incremental 265, rebuild 235 | 2.13× | 0.67× |
| chain | nonimproving | 0.000% / 0.000% | 11,237 [11,189–11,736] | 15,452 [15,140–17,039] | 134 [130–136] | 194 (500) | incremental 500 | 117.79× | 0.72× |

#### Connectivity (undirected): branch→probe per scenario (stream family)

| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |
|---|---|---|---|---|---|---|---|---|---|
| ring | delete | n/a | 6,801 [6,461–7,013] | 3,016 [2,840–3,122] | 3,062 [2,868–3,249] | 3,910 (500) | rebuild 500 | 0.99× | 2.18× |
| ring | insert | n/a | 7,199 [6,909–7,331] | 3,154 [3,092–3,376] | 121 [120–136] | 159 (500) | incremental 500 | 26.19× | 2.20× |
| grid | delete | n/a | 5,158 [5,097–5,246] | 2,342 [2,223–2,379] | 2,382 [2,312–2,482] | 2,974 (500) | rebuild 500 | 0.97× | 2.26× |
| grid | insert | n/a | 5,379 [5,231–5,602] | 2,513 [2,409–2,627] | 119 [106–122] | 152 (500) | incremental 500 | 21.94× | 2.14× |
| components | delete | n/a | 6,454 [6,086–6,896] | 2,865 [2,796–3,513] | 2,837 [2,698–3,379] | 4,164 (500) | rebuild 500 | 1.04× | 2.12× |
| components | insert | n/a | 7,040 [6,986–7,277] | 2,982 [2,923–3,628] | 136 [126–155] | 198 (500) | incremental 500 | 22.50× | 2.30× |
| hub | delete | n/a | 6,373 [6,211–6,686] | 3,224 [3,158–3,793] | 3,057 [3,002–3,470] | 4,299 (500) | rebuild 500 | 1.06× | 1.92× |
| hub | insert | n/a | 7,248 [7,111–7,384] | 3,254 [3,059–3,770] | 125 [116–132] | 157 (500) | incremental 500 | 27.50× | 2.18× |
| chain | delete | n/a | 6,075 [5,953–6,089] | 2,071 [2,057–2,136] | 2,049 [2,034–2,156] | 2,384 (500) | rebuild 500 | 1.01× | 2.88× |
| chain | insert | n/a | 6,480 [6,343–6,495] | 2,501 [2,461–2,858] | 120 [116–128] | 150 (500) | incremental 500 | 21.72× | 2.50× |

#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)

- sssp / chain / global: B/C = 0.52× (500 pairs)
- sssp / chain / decrease: B/C = 0.58× (500 pairs)
- sssp / grid / global: B/C = 0.70× (500 pairs)
- conn / grid / delete: B/C = 0.97× (500 pairs)
- sssp / ring / delete: B/C = 0.98× (500 pairs)
- sssp / grid / delete: B/C = 0.98× (500 pairs)
- conn / ring / delete: B/C = 0.99× (500 pairs)

#### Phase breakdown (stream family, median µs per scenario, `ring` workload)

| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |
|---|---|---|---|---|---|---|---|---|---|
| conn | delete | A | 4,638 | 3.80 | 0.00 | 2,228 | 0.40 | 14.4 | 1,989 |
| conn | delete | B | 1.30 | 89.8 | 4.70 | 2,896 | 21.1 | 0.00 | 99.8 |
| conn | delete | C | 1.40 | 91.4 | 4.90 | 2,923 | 23.8 | 0.00 | 103 |
| conn | insert | A | 4,820 | 20.4 | 0.00 | 2,271 | 0.40 | 14.4 | 2,206 |
| conn | insert | B | 1.50 | 103 | 4.90 | 3,108 | 27.1 | 0.00 | 109 |
| conn | insert | C | 1.40 | 95.5 | 4.50 | 7.50 | 14.4 | 0.00 | 56.1 |
| sssp | decrease | A | 2,523 | 2.40 | 0.00 | 7,205 | 0.50 | 28.6 | 1,292 |
| sssp | decrease | B | 1.60 | 108 | 4.80 | 20,334 | 23.9 | 172 | 135 |
| sssp | decrease | C | 1.60 | 104 | 4.60 | 42.6 | 11.8 | 9.20 | 85.8 |
| sssp | delete | A | 2,524 | 1.60 | 0.00 | 7,251 | 0.50 | 29.1 | 1,295 |
| sssp | delete | B | 1.60 | 107 | 4.70 | 20,187 | 23.5 | 158 | 133 |
| sssp | delete | C | 1.50 | 108 | 4.50 | 20,716 | 23.3 | 155 | 140 |
| sssp | global | A | 2,642 | 8.15 | 0.00 | 7,883 | 0.50 | 28.0 | 1,375 |
| sssp | global | B | 1.50 | 114 | 4.70 | 22,669 | 22.4 | 2,116 | 140 |
| sssp | global | C | 1.50 | 116 | 4.60 | 19,942 | 22.9 | 2,095 | 138 |
| sssp | local | A | 3,234 | 7.05 | 0.00 | 7,500 | 0.60 | 31.2 | 1,698 |
| sssp | local | B | 1.60 | 104 | 4.60 | 20,402 | 23.1 | 167 | 132 |
| sssp | local | C | 1.50 | 103 | 4.40 | 57.0 | 11.7 | 13.3 | 84.3 |
| sssp | mixed | A | 2,510 | 5.90 | 0.00 | 7,201 | 0.50 | 28.3 | 1,288 |
| sssp | mixed | B | 1.60 | 112 | 8.50 | 20,099 | 22.9 | 158 | 129 |
| sssp | mixed | C | 1.60 | 116 | 9.05 | 19,418 | 21.0 | 147 | 131 |
| sssp | nonimproving | A | 3,354 | 9.00 | 0.00 | 7,364 | 0.60 | 29.6 | 1,752 |
| sssp | nonimproving | B | 1.50 | 115 | 5.00 | 20,284 | 22.6 | 147 | 145 |
| sssp | nonimproving | C | 1.50 | 114 | 4.80 | 7.80 | 11.9 | 0.30 | 84.5 |

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 600 | 7,280.2 [6,874.6–7,593.2] | 13,444.6 [12,553.8–16,522.0] | 5,734.6 [5,466.4–5,805.6] | 1.27× | 2.34× | 105.6 | 2,744.4 | 39 scenarios |
| sssp | grid | 600 | 5,794.7 [5,691.2–6,457.7] | 9,110.1 [8,677.9–9,253.7] | 4,706.9 [4,491.2–5,192.7] | 1.23× | 1.94× | 93.6 | 1,967.0 | 48 scenarios |
| sssp | components | 600 | 2,857.0 [2,732.7–2,999.1] | 1,157.0 [1,065.7–1,204.5] | 478.4 [476.1–519.6] | 5.97× | 2.42× | 87.6 | 4,107.4 | 22 scenarios |
| sssp | hub | 600 | 6,741.4 [6,611.9–7,104.3] | 16,115.1 [14,798.2–16,770.9] | 4,538.0 [4,107.3–4,771.7] | 1.49× | 3.55× | 123.5 | 3,871.9 | 32 scenarios |
| sssp | chain | 600 | 7,459.4 [7,246.2–8,334.3] | 10,494.3 [10,381.6–11,341.0] | 9,526.9 [8,923.9–9,830.6] | 0.78× | 1.10× | 87.2 | -3,303.7 | never (C slower per scenario) |
| conn | ring | 200 | 1,826.8 [1,776.1–1,867.8] | 744.7 [727.0–785.0] | 441.3 [404.3–456.6] | 4.14× | 1.69× | 78.3 | 7,336.2 | 11 scenarios |
| conn | grid | 200 | 1,382.4 [1,344.7–1,435.4] | 564.5 [559.2–585.2] | 324.2 [317.9–333.3] | 4.26× | 1.74× | 47.9 | 5,536.0 | 9 scenarios |
| conn | components | 200 | 1,766.6 [1,727.4–1,848.0] | 714.4 [686.7–852.8] | 408.6 [395.0–475.1] | 4.32× | 1.75× | 72.5 | 7,159.4 | 11 scenarios |
| conn | hub | 200 | 1,744.5 [1,717.8–1,816.6] | 798.6 [738.6–905.8] | 457.4 [431.7–505.0] | 3.81× | 1.75× | 89.3 | 6,952.5 | 13 scenarios |
| conn | chain | 200 | 1,685.1 [1,626.1–1,719.7] | 569.0 [561.9–612.5] | 311.9 [309.9–323.7] | 5.40× | 1.82× | 66.2 | 7,193.7 | 10 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

#### One-time costs and memory (median across processes)

| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |
|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | A | 5,571 | 7,576 | 7.6 MiB | 46.2 MiB | 730.9 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | ring | B | 95,712 | 21,012 | 14.9 MiB | 72.7 MiB | 144.6 MiB | 894.3 KiB (100) | 283.6 KiB |
| sssp | ring | C | 98,053 | 20,557 | 14.9 MiB | 72.8 MiB | 141.9 MiB | 317.3 KiB (100) | 289.1 KiB |
| sssp | grid | A | 5,401 | 5,263 | 7.4 MiB | 45.1 MiB | 719.1 MiB | 6.0 MiB (100) | 213.3 KiB |
| sssp | grid | B | 87,661 | 14,612 | 14.7 MiB | 71.3 MiB | 144.5 MiB | 890.3 KiB (100) | 283.6 KiB |
| sssp | grid | C | 89,602 | 14,377 | 14.7 MiB | 71.3 MiB | 145.8 MiB | 291.0 KiB (100) | 289.1 KiB |
| sssp | components | A | 5,521 | 701 | 7.6 MiB | 46.3 MiB | 731.4 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | components | B | 99,843 | 1,820 | 14.2 MiB | 72.7 MiB | 72.7 MiB | 156.2 KiB (100) | 283.6 KiB |
| sssp | components | C | 92,096 | 1,828 | 14.2 MiB | 72.7 MiB | 72.8 MiB | 99.0 KiB (100) | 289.1 KiB |
| sssp | hub | A | 4,934 | 8,052 | 7.6 MiB | 47.3 MiB | 735.6 MiB | 6.1 MiB (100) | 213.3 KiB |
| sssp | hub | B | 121,892 | 26,881 | 14.9 MiB | 72.5 MiB | 164.1 MiB | 996.0 KiB (100) | 283.6 KiB |
| sssp | hub | C | 113,232 | 25,518 | 14.9 MiB | 72.6 MiB | 158.9 MiB | 407.4 KiB (100) | 289.1 KiB |
| sssp | chain | A | 5,753 | 7,765 | 7.4 MiB | 44.5 MiB | 713.8 MiB | 6.0 MiB (100) | 213.3 KiB |
| sssp | chain | B | 88,995 | 15,846 | 14.6 MiB | 70.9 MiB | 144.7 MiB | 880.5 KiB (100) | 283.6 KiB |
| sssp | chain | C | 85,680 | 15,584 | 14.6 MiB | 70.9 MiB | 146.5 MiB | 734.0 KiB (100) | 289.1 KiB |
| conn | ring | A | 11,633 | 2,456 | 13.8 MiB | 65.5 MiB | 1.2 GiB | 10.5 MiB (100) | 211.1 KiB |
| conn | ring | B | 85,729 | 3,435 | 13.6 MiB | 82.3 MiB | 109.6 MiB | 510.0 KiB (100) | 217.2 KiB |
| conn | ring | C | 89,149 | 3,403 | 13.6 MiB | 82.3 MiB | 109.4 MiB | 295.4 KiB (100) | 222.7 KiB |
| conn | grid | A | 7,661 | 1,964 | 9.2 MiB | 48.5 MiB | 838.3 MiB | 7.2 MiB (100) | 211.1 KiB |
| conn | grid | B | 55,536 | 2,514 | 11.1 MiB | 60.2 MiB | 97.7 MiB | 504.2 KiB (100) | 217.2 KiB |
| conn | grid | C | 55,342 | 2,420 | 11.1 MiB | 60.2 MiB | 96.6 MiB | 289.5 KiB (100) | 222.7 KiB |
| conn | components | A | 11,730 | 2,301 | 13.8 MiB | 65.3 MiB | 1.2 GiB | 10.5 MiB (100) | 211.1 KiB |
| conn | components | B | 84,245 | 3,409 | 13.6 MiB | 82.3 MiB | 109.6 MiB | 510.2 KiB (100) | 217.2 KiB |
| conn | components | C | 83,605 | 3,536 | 13.6 MiB | 82.3 MiB | 109.1 MiB | 298.6 KiB (100) | 222.7 KiB |
| conn | hub | A | 11,966 | 2,320 | 11.9 MiB | 62.7 MiB | 1.0 GiB | 9.2 MiB (100) | 211.1 KiB |
| conn | hub | B | 85,003 | 3,877 | 12.6 MiB | 76.4 MiB | 112.4 MiB | 540.6 KiB (100) | 217.2 KiB |
| conn | hub | C | 100,337 | 3,862 | 12.6 MiB | 76.4 MiB | 112.4 MiB | 326.0 KiB (100) | 222.7 KiB |
| conn | chain | A | 10,336 | 1,602 | 13.3 MiB | 64.3 MiB | 1.1 GiB | 10.2 MiB (100) | 211.1 KiB |
| conn | chain | B | 77,409 | 2,224 | 13.4 MiB | 79.7 MiB | 108.4 MiB | 503.9 KiB (100) | 217.2 KiB |
| conn | chain | C | 75,827 | 2,290 | 13.4 MiB | 79.6 MiB | 106.4 MiB | 289.3 KiB (100) | 222.7 KiB |

Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary (allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and includes allocator caches, so the two are not interchangeable.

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

#### Complete repeated workflow (stream family; one process = ingest + first index + every scenario's branch→probe, materialization and drop)

| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |
|---|---|---|---|---|---|---|---|---|---|---|
| sssp | ring | 60 | 9.1 [8.8–10.7] | 12.3 [11.9–12.4] | 7.2 [6.9–7.2] | 1.28× | 1.71× | 1.3 | 54.5 | 25 scenarios |
| sssp | grid | 60 | 9.1 [8.9–9.3] | 11.0 [10.6–12.2] | 6.9 [6.6–7.7] | 1.31× | 1.59× | 1.3 | 57.4 | 24 scenarios |
| sssp | components | 60 | 4.6 [4.5–4.9] | 2.8 [2.7–3.1] | 2.3 [2.3–2.5] | 2.02× | 1.24× | 1.2 | 58.8 | 21 scenarios |
| sssp | hub | 60 | 8.1 [7.9–8.8] | 9.4 [9.0–10.1] | 4.4 [4.3–4.5] | 1.85× | 2.15× | 1.3 | 83.7 | 16 scenarios |
| sssp | chain | 60 | 12.0 [11.7–12.5] | 17.6 [17.0–18.2] | 9.8 [9.3–10.6] | 1.23× | 1.80× | 1.4 | 59.7 | 23 scenarios |
| conn | ring | 20 | 2.5 [2.4–2.7] | 2.0 [2.0–2.1] | 1.8 [1.7–1.9] | 1.44× | 1.14× | 1.0 | 88.1 | 12 scenarios |
| conn | grid | 20 | 2.1 [2.0–2.4] | 1.6 [1.5–1.9] | 1.4 [1.3–1.4] | 1.49× | 1.17× | 0.8 | 72.6 | 11 scenarios |
| conn | components | 20 | 2.5 [2.3–2.7] | 2.0 [1.9–2.3] | 1.8 [1.7–2.1] | 1.37× | 1.09× | 1.0 | 84.5 | 12 scenarios |
| conn | hub | 20 | 2.1 [2.0–2.2] | 1.7 [1.7–1.8] | 1.6 [1.5–1.6] | 1.31× | 1.10× | 0.9 | 70.2 | 13 scenarios |
| conn | chain | 20 | 2.4 [2.3–3.7] | 2.0 [1.9–2.0] | 1.7 [1.7–1.7] | 1.40× | 1.16× | 1.0 | 84.4 | 12 scenarios |

The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" divides C's extra one-time cost (ingestion into the persistent structure and the first index) by its median per-scenario saving over A.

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
