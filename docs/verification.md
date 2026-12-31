# Verification

Everything the project claims is backed by a command you can rerun. `scripts/verify.py` drives
the checks and writes machine-readable evidence (commands, exit codes, test counts, durations and
a source fingerprint that includes uncommitted files) to `build/evidence/<profile>-<timestamp>/`, a
directory that no other run uses: a second run of the same second gets a number at the end of its name.
The fingerprint hashes every source, build and test input (the crates, the Python package, tests,
examples, scripts, the documentation pages, the site with its demos and their data, the CI workflows,
the manifests and requirement files, and the readme and license files that pyproject.toml packs into
the distributions), never generated output or caches. It is made from the names below the checkout and
the bytes of the files: the same sources have the same fingerprint wherever the checkout lies, and on
every platform. Only files that no build and no check reads are left out, and the ledger `STATUS.md`,
because writing a result down would outdate it; a self-test fails for a file of the repository that is
neither covered nor known to be one of these.
A profile exits nonzero when a mandatory step fails, errors, times out or cannot run because a tool
is missing; a missing tool is never reported as a pass. Exit code 0 is not enough either: a test
step that prints no recognized summary, executes no test (for example everything filtered out or
skipped), skips a test for a reason that is not a known platform condition, runs another number
of tests than a fixed suite has (the acceptance contract: 8, its oracle alone: 2) or, for the
property campaign, reports fewer than 1,000 directed or undirected histories is recorded as
INCOMPLETE and fails the profile. What the Python suite needs on each interpreter, and the only
reasons for which it may skip a test there, are [listed below](#test-requirements-by-interpreter);
it runs verbosely so that every skip reason is in the log. The GPU tests name their adapter
or state that none was found (they return without running, which CI forbids with
`CHRONOGRAPH_REQUIRE_GPU=1`).

Every step has a time limit: half an hour, an hour for the longest ones (such as the release-mode tests and the
Python suite on the instrumented extension), eight hours for a benchmark. A command is over when it has
ended and no process that it left behind can write its output or its errors any more. At its limit it is ended
with every process that it started, those that it left behind included. The step is an ERROR, its log has
what was printed until then, and the other steps run. If a process cannot be ended, the log says so, and the
run does not wait for it; what the process still prints comes behind that. The log grows with the output and
the summary with every step (`UNFINISHED` until the last one), so a run that is ended from outside leaves
both. It leaves none of its processes: on Windows however it is ended, elsewhere by SIGINT, SIGTERM or SIGHUP.

Some checks run inside the script. The commands that they need (`git ls-files`, `cargo metadata`, an interpreter
that is asked for its version) share the limit of the check: at the limit the one that runs is ended with all
its processes, and no other one starts. A computation cannot be ended, so the run goes on without it. It has no
late effect, because what changes files is a step of its own. The few commands outside of every step have five
minutes.

| POSIX | PowerShell |
|---|---|
| `python3 scripts/verify.py --profile quick` | `python scripts\verify.py --profile quick` |
| `python3 scripts/verify.py --profile full` | `python scripts\verify.py --profile full` |
| `python3 scripts/verify.py --profile dist` | `python scripts\verify.py --profile dist` |
| `python3 scripts/verify.py --profile bench` | `python scripts\verify.py --profile bench` |

## Profiles

A profile consists of parts, and `--parts` chooses some of them, for example
`python scripts/verify.py --profile full --parts lint,tests`. Without it, all of them run one after the other. CI runs
them side by side ([below](#continuous-integration)).

| Profile | Parts |
|---|---|
| quick | `lint`, `tests`, `workspaces` (those of the benchmark and the GPU kernels, and an example), `scripts`, `documents` |
| full | those of quick, `release`, `docs`, `campaigns`, `controls`, `ffi`, `smoke`, `alternatives`, `coverage`, `dependencies` |
| dist | `wheels` (and the source distribution that they are built from), `crate`, `crate-tests` |

Scratch directories (fresh virtual environments, built artifacts, the disposable copy used by the
mutation controls) are created under the system temporary directory with names containing spaces
and are deleted when the profile ends; set `CHRONOGRAPH_KEEP_TEMP=1` to keep them for inspection.
Logs and summaries always stay under `build/evidence/`.

**quick** — `cargo fmt --check`; `cargo clippy --workspace --all-targets -D warnings`; native tests
(`cargo test --locked`, including the quick property subset and the WebAssembly protocol tests,
which run natively), four test programs at a time (`scripts/parallel_cargo_test.py`, which takes the arguments of
`cargo test`; cargo runs one after the other); the same fmt/clippy/test trio for the benchmark harness, which is a separate
Cargo workspace (`crates/chronograph-bench`, own `Cargo.lock`, so its output-only `serde_json`
dependency never enters the lockfile shipped in the source distribution) and for the GPU kernels,
a third workspace (`crates/chronograph-gpu`, own `Cargo.lock`; its tests name the adapter they ran
on or skip without one); the Rust Tokyo example; `ruff check` and `ruff format --check` (pinned in
`requirements-dev.txt`); the self-tests of the benchmark, verification and mutation scripts
(`tests/scripts`, standard library only); the tests of the documentation site generator
(`tests/site/test_build_site.py`, run with the pinned tool environment because they need
`markdown`); documentation links; the version (every manifest, the changelog and each place where the
documentation names the current version agree with `pyproject.toml`) and the tables (a row with more
cells than its header loses them on the page); the license metadata (MIT OR
Apache-2.0 in every Cargo manifest and in `pyproject.toml`, license files present);
`THIRD-PARTY-NOTICES.txt` against Cargo.lock and the vendored test suites, each of which it must list
(`scripts/third_party_notices.py --check`); the acceptance oracle.

**full** — quick plus: release-mode tests (deep-history and long-chain stress in subprocesses at
full size), with the Cargo profile `release-tests`: optimized, without debug assertions and overflow checks, but
without link-time optimization, which would treat the library again for each of the sixty test programs; rustdoc
with `-D warnings` and doc tests; the full property campaign (1,000 directed
and 1,000 undirected histories), 5,000 histories of eight kinds of graphs for each of the four tests of merges that
are made again, and 2,000 for each model of merges (400 for the one of RDF as a set of triples); mutation controls
(`scripts/mutation_controls.py`); an FFI pass
(fresh wheel, installed acceptance and the whole Python test suite); the smoke benchmark with
report; line coverage of `chronograph-core` (threshold 90%) from one set of instrumented binaries —
its Rust tests, the external consumer's tests, and the whole Python test suite run against an
instrumented build of the extension module (`cargo llvm-cov show-env`, then
`cargo llvm-cov report --object`), because the algorithm library is verified mainly by the Python
oracles; the step also reports the versioned core and the algorithm library separately;
dependency advisories
(`cargo audit --deny warnings` on the lockfiles of all three Cargo workspaces: the root, the
benchmark harness and the GPU kernels) and the license inventory of the same three workspaces
(`licenses-cargo.json` attributes every crate to the workspaces that use it; a workspace whose
metadata cannot be read, or a `Cargo.lock` outside these workspaces, fails the step). The license
policy is an explicit list of reviewed licenses in `scripts/verify.py` — MIT, Apache-2.0 (also with
the LLVM exception), BSD-2-Clause, ISC, Zlib and Unicode-3.0: an SPDX expression passes when one of
its alternatives uses these alone, so `MIT OR Apache-2.0 OR LGPL-2.1-or-later` passes and
`MIT AND EPL-2.0` does not; any other identifier (copyleft or not, `LicenseRef-…` included), any
other exception and any malformed expression fail the step until the license is reviewed. Coverage
and advisories are mandatory steps: a missing tool is reported as UNAVAILABLE and fails the
profile. The `x86_64-pc-windows-gnu` Rust toolchain ships no profiler
runtime, so on a Windows host without the MSVC tools coverage is UNAVAILABLE and the profile cannot
pass locally; CI runs all of its parts on Linux. The wheel has no Python
runtime dependencies, so there is no Python advisory scan; development and test tools are pinned in
`requirements-dev.txt` and `requirements-test.txt`.

**dist** — for the requested CPython versions (default: 3.11–3.15, 3.14t and 3.15t) the profile
builds the source distribution, and from it, unpacked outside the checkout so that a missing file would show, the wheel
family an installer would pick for that interpreter: `cp311-abi3` (built with CPython 3.11), `cp314-cp314t` or
`cp315-abi3.abi3t` (built with free-threaded 3.15). It does so in isolated environments (`uv build`, maturin 1.16.0),
and checks tags, packed files and metadata. A wheel holds the files of `python/chronograph` that git tracks, byte for byte,
one extension module whose name fits the tags, `LICENSE-MIT`, `LICENSE-APACHE` and
`THIRD-PARTY-NOTICES.txt` under `.dist-info/licenses/` and the records of the build. `RECORD` lists each of
them once with its digest and size, in rows of exactly three fields. The check refuses what uv or pip
refuse, such as a size that is no number, records that are not UTF-8, bytes around the archive, or a
compression method that only some installers know. The sdist holds the package, the two crates that the
extension is built from, the manifests and the same three license files. A missing file fails the check, and so does any other one: a stray
module in the source directory, a second extension module or a file that an earlier build left. The headers
are parsed and compared whole: the file name can be read in one way only and names the tags of the family for a
platform of native code, the `Tag` headers name the same, and name, version,
summary, supported CPython versions, license, classifiers and links in `METADATA` and in the sdist's
`PKG-INFO` are exactly what `pyproject.toml` declares, none repeated or missing. The description, the
page of the package on PyPI (`python/README.md`), stands there without the repository around it: a
relative link or image in it fails the check, as it does in the readme of the crate, and a test of the
site build finds the page, the heading or the file behind every link to the site and to the repository.
Then, per version: fresh venv under a temporary path containing spaces,
wheel install, provenance check (the loaded native module lives in that venv),
`python -I <absolute path>/acceptance/test_public.py` from outside the checkout, the examples
(`what_if.py`, `quickstart.py`, `typed_consumer.py`), installation of `requirements-test.txt`, the
whole Python test suite (`python -I -m unittest discover tests/python`, with
[what it needs on this version](#test-requirements-by-interpreter)), and
`mypy.stubtest` comparing `_native.pyi` with the compiled module. Finally `mypy --strict` over the
installed package, the examples and the Python tests. For Rust, `cargo package` packs `chronograph-core` as for crates.io.
The archive must hold every file that git tracks in the crate's directory, as it is there, and nothing else: the
readme, both license files, and the vendored test suites, each with its license. The crate's whole test suite then runs from
the unpacked archive, outside the checkout, with the six conformance tests (the openCypher TCK and the
W3C suites for RDF, JSON-LD, SHACL and SPARQL 1.0, 1.1 and 1.2) among those that pass, and an external Cargo project and the Rust
example of the README build against the archive. The wheels and the source distribution are kept in
`build/dist/<name of the run>/` with their SHA-256 sums, which the evidence has as well.

**bench** — the smoke and standard benchmark profiles (`scripts/bench.py`) and their reports
(`scripts/bench_report.py`); `--with-target` adds the stretch profile when resources allow.

**Outside the profiles: the real WebAssembly module.** No profile builds the `wasm32` module or
runs the JavaScript wrapper; the profiles check the WebAssembly protocol natively only. The smoke
test of the real module through the wrapper (`tests/wasm/smoke.mjs`, which also runs the
Playground's and the [Ontology Studio](ontology-studio.md)'s application logic) runs in the
workflow Pages (see [below](#continuous-integration)) or by hand, with the `wasm32-unknown-unknown`
Rust target and Node.js installed. The same workflow runs the playback logic of the
[Resilience Lab](resilience-lab.md) page (`tests/site/resilience_lab.mjs`) on a small report, the
network of [Constellation](constellation.md) on the engine (`tests/site/constellation.mjs`), both programs of the page
[Side by side](https://yoichiozaki.github.io/chronograph/demo/beside/) (`tests/site/beside.mjs`) and the
tests of the benchmarks of the demos (`tests/site/demo_benchmarks.mjs`). The
headless browser checks of the documentation pages (`tests/site/docs_browser.mjs`), of the Playground
(`tests/site/playground_browser.mjs`) and of the five demos on a built site
(`tests/site/demo_browser.mjs`, `tests/site/ontology_studio_browser.mjs`,
`tests/site/resilience_lab_browser.mjs`, `tests/site/constellation_browser.mjs` and
`tests/site/beside_browser.mjs`, with the harness
they share in `tests/site/browser.mjs`) need a Chrome, Edge or Chromium. The workflow runs them on the site
of every pull request and on the one it is about to deploy, with the runner's Chrome (`CHRONOGRAPH_REQUIRE_BROWSER=1`, so a missing
browser fails instead of skipping), after the playback logic on the report it has just computed. Both take
reports of small networks as well, which `tests/site/lab_reports.py` makes with other parameters.
`CHRONOGRAPH_BROWSER_FLAGS` adds command-line flags of the browser: with `--disable-gpu` the
processor draws, as on the runner, which has no graphics card. An error outside the checks counts as
a failed check, and the browser ends with its check however that ends, also when somebody stops it.
Locally they run by hand:

```bash
rustup target add wasm32-unknown-unknown
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm
node tests/wasm/smoke.mjs   # or: node tests/wasm/smoke.mjs path/to/chronograph_wasm.wasm
node tests/site/resilience_lab.mjs                       # or with a report: ... build/site/demo/resilience/data.json
node tests/site/constellation.mjs
node tests/site/beside.mjs
node tests/site/demo_benchmarks.mjs
node tests/site/docs_browser.mjs build/site              # after scripts/build_site.py
node tests/site/playground_browser.mjs build/site
node tests/site/demo_browser.mjs build/site
node tests/site/ontology_studio_browser.mjs build/site
node tests/site/resilience_lab_browser.mjs build/site    # and reports: ... build/lab/*.json
node tests/site/constellation_browser.mjs build/site
node tests/site/beside_browser.mjs build/site
```

### Test requirements by interpreter

`requirements-test.txt` pins the independent implementations that the Python suite compares with, and the
profiles install them next to the wheel. The dist profile fails without one that is required, and for a
skip that this table does not give for the interpreter.

| | CPython 3.11, 3.12, 3.14, 3.15 | CPython 3.13 | CPython 3.14t, 3.15t |
|---|---|---|---|
| NetworkX, rdflib, owlrl, pyshacl | required | required | required |
| NumPy (values that `from_networkx` converts), SciPy (HiGHS, for the exact solvers), PyArrow, Polars, pandas and DuckDB (tables for `from_arrow` and `to_arrow`) | skipped: `numpy is not installed`, `scipy is not installed`, `pyarrow is not installed`, `polars is not installed`, `pandas is not installed`, `duckdb is not installed` | required | skipped: `numpy is not installed`, `scipy is not installed`, `pyarrow is not installed`, `polars is not installed`, `pandas is not installed`, `duckdb is not installed` |
| pytest (for `scripts/networkx_suite.py`, on Linux) | not installed | required | not installed |
| an import leaves the GIL disabled (`test_threads.py`) | skipped: `free-threaded CPython only` | skipped: `free-threaded CPython only` | runs |
| a membership check of a repository releases the GIL (`test_repository.py`) | runs | runs | skipped: `no GIL to release` |

So one version runs every comparison, and the others show that the package needs none of the packages
in the second row. The coverage step of the full profile runs the suite on the interpreter that runs the
script, and lets it skip what needs them on every version.

The suite runs in four processes (`scripts/parallel_unittest.py`, which finds the tests of
`python -m unittest discover` and reports them as it does). The longest comparisons with other implementations try
random cases, always the same ones. So each wheel gets all of them on the first interpreter that installs it, and
one in four on the others and in the coverage step (`tests/python/_cases.py`, `CHRONOGRAPH_ONE_CASE_IN`). There,
too, the report of the Resilience Lab that the tests examine is one of a smaller network.

## Test inventory

For work limits, `src/tests.rs` counts the entries and writes implied by small random edits,
not the counters of an earlier run. It tries every limit from zero through one above that count,
checking the mode, reason and answer against a fresh build. For shortest paths the unit is
an invalidated label. `src/savepoint.rs` interleaves readers and a sibling with a failed attempt
on one thread and compares them with a lineage that never saw it.

The consecutive-poll tests in `src/cancel/tests.rs` use small inputs to skip no stops while
loading and exporting snapshots, composing diffs, constructing and checking linear programs,
importing and exporting RDF and building indexes. They retry on the same inputs. Run the
separate 200,000-element check for gaps above 50 ms alone on an idle machine:

```text
cargo test --locked -p chronograph-core --profile release-tests --lib -- cancel::watch::timing --ignored --nocapture --test-threads=1
```

| Layer | Location | What it proves |
|---|---|---|
| Internal unit tests | `crates/chronograph-core/src/{pvec,adjacency,symbols,graph,sha256,cores,tests}.rs` | trie path copying and dense conversion with sharing for every leaf width against a dense model; every adjacency operation against a sorted model across the flat limit and block boundaries (blocks split, drained blocks merge with a neighbour), lookups of present and absent neighbours, with exact counts of shared and rewritten blocks; hub-heavy version trees against a map model, one block copied per hub edit; storage footprints equal to the allocations an edit made; content digests, canonical bytes, commit IDs and index results equal to fingerprints from the previous storage layout; interning, radix-sort duplicate detection, sibling isolation, O(1) branching, drop of long histories, atomic failed edits and batches, dense-vs-sparse label equivalence (also with switches in the middle of an update, against Bellman-Ford), every error's class and message, SHA-256 against the FIPS 180-4 vectors, k-order relabeling and label exhaustion; after every step of random histories under both policies: the SCC label/interval, certificate and boundary-list invariants, the whole k-order (levels, links, labels, every `deg⁺`) and flow capacity, conservation and maximality, each against a fresh build |
| Static algorithms | `tests/static_algorithms.rs` | BFS/DFS/Dijkstra vs Bellman-Ford and reference traversals on plain maps; tie policy; Unicode; insertion-order independence; 100,000-node chain |
| Structure | `tests/structure.rs` | SCCs vs mutual reachability, smallest topological orders or real cycles, spanning forests vs Prim's total weight and uniqueness; SCCs of a 300,000-node graph without recursion |
| Diffs and lineage | `tests/diffs.rs`, `tests/lineage.rs`, `tests/python/test_indexes.py` | sibling/ancestor/reverse diffs, net-zero edits, target reconstruction from diffs, distance diffs, history, ancestry, common ancestors; `diff` of every index between arbitrary versions of random branching histories, in both directions and under both policies, against the difference of the answers of the model (in Python: of NetworkX), and the slots it reads after one edit of a graph with 10,000 nodes (`src/tests.rs`) |
| Incremental SSSP | `tests/incremental_sssp.rs` | counters on tiny graphs, every scenario of the build contract, 12,000-node unreachable-component case (no scan, no rebuild), the dense switch at exactly its write threshold, random histories (also across the dense switch on a 700-node ring) vs Bellman-Ford |
| Dynamic SSSP | `tests/dynamic_sssp.rs` | exact dynamic counters for a closure, raised non-tree arcs, the rebuild threshold, root removal, reverse indexes, disconnection, long chains of updates, random version trees (4 configurations × directed/undirected × 260 steps) vs Bellman-Ford with witnesses and determinism |
| Connectivity | `tests/connectivity.rs`, `tests/dynamic_connectivity.rs` | union-find vs traversal, sibling chains, weak connectivity, verified removals, disconnecting removals, budgets |
| Strong components | `tests/strong_components.rs` | components, acyclicity and every `reaches` / `strongly_connected` pair vs mutual reachability on a map model over random histories (both policies); merges, splits, label-interval exhaustion, the search budgets and the smaller budget of arcs across a wide label interval; certificate repairs and boundary lists against the invariants, a fresh build and the static algorithm after every step of random histories (`src/tests.rs`) |
| Triangles and cores | `tests/triangles_cores.rs` | per-node triangles, clustering and transitivity vs common-neighbor counting; core numbers vs iterative peeling; flat core structures, dense batches, budgets |
| Maximum flow | `tests/max_flow.rs` | value and minimal cut vs Edmonds–Karp on a map model over random histories (both policies, both graph kinds), warm starts, cut reuse with and without reductions, repairs, solves from zero reported as rebuilds, exact counts of examined entries, terminals |
| Minimum spanning forest | `src/msf.rs` (unit tests), `tests/spanning_forest.rs`, `tests/python/test_spanning_forest.py` | path maxima and their tie order, the replacement search and the forest's structure after every step of random histories; every version of random branching histories (both policies, jumps from ancestors, multigraphs, ties) vs Kruskal on a map model, a cycle-property certificate and `minimum_spanning_forest`; exact counters, budgets and trie sharing; NetworkX edges (distinct weights) and total weights (ties) in Python |
| Dominator trees | `tests/dominators.rs`, `src/dominators.rs`, `tests/python/test_dominators.py` | every immediate-dominator, dominance and reachability query vs the definition (deleting a candidate and retesting reachability) and every tree vs `dominator_tree` over random branching histories (both policies, both graph kinds, multigraph lineages, jumps from ancestors); the search's affected nodes vs Lemma 2.5 by brute force and vs fresh builds; exact counters, growing removal regions, both rebuild rules, a 100,000-node chain; NetworkX `immediate_dominators` in Python |
| Discarded branches | `src/tests.rs` | every kind of index follows random histories on two lineages that differ only in what discarded branches interned, with the usual and with tiny work budgets: equal modes, reasons, counters (all but `copied_blocks`) and results at every step |
| Resilience and analytics | `tests/resilience.rs`, `tests/analytics.rs` | bridges and articulation points by deleting and recounting components, dominators by deleting candidates and retesting reachability; PageRank vs its formula, CDLP vs its rule, content independence |
| Change sets | `tests/change_sets.rs` | inverse and composition vs direct diffs (with associativity), boundary checks, content diffs across lineages, digests identify content not history, element histories |
| Merges | `tests/merge.rs`, `src/merge_base/tests.rs`, `tests/python/test_merge.py` | every conflict kind, atomicity, idempotence, cherry-pick and revert, malformed change sets, 800 random merges vs an independent three-way model; merges of branches that were merged before vs a definition by sets of commits, on random histories with repeated and crossed merges, reverts, rebases, parallel edges and merges that something else has made (160 histories, about 28,000 merges in memory, after a reload and from a copy over HTTP; `CHRONOGRAPH_PROPTEST_CASES`): content, conflicts, `merge_bases` and `merge_changes`; the steps of a merge, counted, are the same after 40 and 400 rounds of nine ways to merge branches, and those of a load follow the number of merges |
| Rules for conflicts | `tests/merge_rules.rs`, `tests/python/test_merge.py`, `tests/python/test_repository.py`, `crates/chronograph-wasm/src/tests.rs` | either side wins every conflict of 3,000 random pairs of versions, for eight kinds of graphs, vs a definition on plain maps, by a merge in both directions, its change set, a rebase and a revert; the same for branches that have merged each other (1,500 each), and what later merges make of the result, also after a load (400 each). Merges with random decisions are made again on the common version, on what they have merged and on versions that have taken something back: the whole content for 1,000 each, and value by value vs the definition for 3,000 each, on two random versions one after the other. Lines of commits that merge each other, with random decisions, come out as they were beside something unrelated, and nobody is asked (600 each); so does what a rebase on any version has made of them. In such a rebase the answers of the caller stand, what nobody has known does not go without a question, and what the caller has decided against does not come back (1,000 each). Other seeds and numbers: `CHRONOGRAPH_PROPTEST_SEED`, `CHRONOGRAPH_PROPTEST_CASES`. Nobody is asked about the same thing twice. One triple with every combination of three annotations on both sides and in the common version |
| Implied nodes | `tests/implied_nodes.rs`, `src/merge_base/tests.rs`, `src/cancel/tests.rs`, `crates/chronograph-wasm/src/tests.rs`, `tests/python/test_merge.py`, `tests/python/test_rdf.py`, `tests/python/test_repository.py`, `tests/wasm/smoke.mjs` | every function that applies the three-way rule, with nodes that follow from their edges: small graphs of all four kinds in which one side takes what the other one uses, or each takes a part of it, in both orders; triples with annotations, which both sides add, take and move between their two forms, in both orders through each of these functions; random histories of RDF (60, about 6,800 merges, `CHRONOGRAPH_PROPTEST_CASES`) vs a model that knows sets of triples and a set of annotations for each of them only, and vs the digest of what comes out, loaded again: merges and their change sets, changes applied to other versions, reverts, corrections, rebases with merges among the commits, two writers of a repository before and after a load, with the option and without, and shortened histories; in Python vs the sets of triples that rdflib reads. Any graphs, also with nodes that stand alone, vs the definition of merges by sets of commits with this rule in it, in all merges of a history or in some (2 × 160 histories, about 58,000 merges), and triples whose annotations are elements in that definition (60 histories, about 10,000 merges), also where both sides have merged the same branches about one triple in different orders, for some rounds, and what comes out is rebased (90 histories, about 1,700 merges with several bases). The steps of a merge, counted, after 40 and 400 rounds, after 110 and 130 about an annotated triple, and at a hub; a base that cannot be found; a stop at every poll |
| Serialization | `tests/serialization.rs` | the CRC-32 test vector, random round trips, canonical bytes, every truncation and single-bit flip, crafted inputs with valid checksums, 20,000 random inputs (no panic, no unbounded allocation) |
| Attributes | `tests/attributes.rs` | attribute edits, diffs, inverses, merges and histories vs a nested-map model over 60 random rounds; random batches of assignments with repeated, unknown and invalid ones among them vs applying them one by one, up to the first error; atomicity; sharing between versions; the frozen version-2 encoding and 20 malformed attribute sections |
| Time travel | `tests/time_travel.rs` | every ancestor of random branching histories rebuilt and compared byte for byte with the committed version; rebuilt versions diff, branch and move indexes like the originals; timestamp rules, `as_of`, serialization; version ID parsing |
| New histories | `tests/without_history.rs`, `src/tests.rs`, `tests/python/test_time_travel.py`, `tests/wasm/smoke.mjs` | the new root holds the bytes, digest, message and time of its version and knows nothing before it; every kind of index follows random streams across cuts and equals one built on the version, also when it jumps past the new root; 1,500 versions with 30 cuts against Bellman-Ford; indexes of other versions, merges, rebases and common ancestors are refused, diffs in every direction reproduce the content; the old commits are freed although an index moved on, and 200,000 versions need no more memory than the first 20,000; a repository stores the new history |
| Corrections | `tests/rewrite.rs`, `src/tests.rs`, `src/merge_base/tests.rs`, `tests/stress.rs`, `tests/python/test_time_travel.py` | rebase, amend and revert keep messages, timestamps and merge records; a rebase leaves out what the new base has merged and makes merges again (also on random histories, vs a definition), and its copies of commits are nothing new for a version that knows the originals; on random histories with merges (128 + 128 by default, `CHRONOGRAPH_PROPTEST_CASES`), `revert` of every commit on every version equals `apply_diff(diff(commit, parent))` and fails exactly when it does, and refuses exactly the commits the version does not contain by the test's own records of parents and merges; a merge keeps the version it merged alive until it is dropped; the search visits each newer version once (criss-cross merges); a chain of nested merges searched and dropped on a 256 KiB stack |
| Real-valued costs | `tests/real_weights.rs` | Dijkstra, Bellman–Ford, Johnson, negative cycles and spanning edges vs brute force over 900 random graphs with exact dyadic costs, and over 1,600 with 64-bit integer costs that floats round, 400 of them beside fractions |
| Temporal paths | `tests/temporal.rs` | earliest arrival (with paths and their legs), latest departure, fastest and shortest journeys vs enumeration of every journey on 500 random contact graphs (instantaneous chains included); time windows, and that adjacent ones split the contacts whatever the types of the times |
| Incremental measures | `tests/incremental.rs`, `tests/python/test_incremental.py` | PageRank index within its tolerance of a converged power iteration after more than 1,000 updates along random branching histories (node and edge additions and removals, both graph kinds, two damping factors), updates cheaper than builds; local indexes equal to recomputation for radii 1 and 2 with attribute changes, recomputing only the neighborhood; NetworkX PageRank as the oracle in Python |
| Queries | `tests/query.rs`, `tests/python/test_query.py`, `src/lookup.rs` and `src/query/seek/tests.rs` (unit tests) | single-edge filters with parameters, cycles under relationship uniqueness, variable-length trails, aggregation, multi-clause joins and subqueries inside comprehensions against brute force on random graphs; random expressions written with the fewest and with all parentheses; every kind of nesting at the limit and beyond it, and 100,000 operands, on a 1 MiB stack; which columns hold nodes or relationships, as the statement tells it, for every form of expression, in the tables of the TCK (`tests/tck.rs`) and in the rows of random queries at every version of random histories (`tests/standing_queries.rs`); averages and conversions of strings against exact arithmetic; Cypher three-valued logic, arithmetic and functions; labels, types, ordering and paging; syntax errors with positions and runtime errors; NetworkX and `fractions` as the oracles in Python; lookups: random queries and statements on attributes of every type, lists with nulls and NaN included, against operands of every type, lists with nodes and relationships included, many of whose conditions raise an error on some nodes, with lookups by handles, on the dense adjacency and starting over between them against trying every node, in rows, order, errors, counters and content (`CHRONOGRAPH_LOOKUP_CASES`, 400 graphs each by default); conditions of every form that can fail (`tests/common/failing.rs`) after one that nothing meets, by hand and in the random queries, against a twin of the query in which every condition waits for those before it; a subquery whose answer is kept for all rows against the same one asked for every row, in queries, statements that change what it asks for, `UNION`, `explain` and standing queries, with row limits; `COUNT { ... }` that stops when a comparison is settled against a model that goes through the matches in order, with errors, row limits, pages, `DISTINCT` and `UNION`, compared with numbers of every kind (`CHRONOGRAPH_COUNT_CASES`); the indexes against the attributes after every step of random histories with branches, failed transactions and versions rebuilt from later ones; exact counts of the nodes tried and of the indexes built; `IN` (`src/query/lists.rs`, unit tests): the set of a list against going through the list for values of every type, against a row for each item (`UNWIND`) and against `any` and `none`, in queries, statements and standing queries at the next version, with exact counts of the items gone through; that the rows of a clause share the lists and maps of the ones before |
| Datalog | `tests/datalog.rs`, `src/datalog/*.rs` (unit tests), `tests/python/test_datalog.py`, `crates/chronograph-wasm/src/datalog.rs` | random stratified programs (recursion, mutual recursion, negation, aggregates with several atoms and negation in their bodies, arithmetic, inline facts) against an independent naive fixpoint evaluator at every version of random branching histories (insertions, deletions, weight and attribute changes; directed and undirected), evaluated fresh, moved under both policies and from the root, every explanation checked step by step (rule instances whose premises come later and hold, as do their other literals, down to snapshot facts), the counters of changed facts against the difference of the two versions; results per named graph against the same evaluator along multigraph histories; the conservative policy's decisions and reasons against the facts that each commit deletes; sums of values added and removed in every order against arbitrary-precision integers; the value dictionary against a recount of the facts; nesting at and beyond the limit and chains of 100,000 operands on a 1 MB stack; transitive closure vs `algorithms::transitive_closure` and BFS, same generation vs brute force, an OWL 2 RL-like rule set (`cax-sco`, `scm-sco`, `prp-trp`, `eq-sym`, `eq-trans`, `rdf:first`/`rdf:rest` lists) on an RDF multigraph; positioned errors, exact arithmetic, limits, policies and budgets, exact counters, sharing between versions; the persistent B+ tree against a sorted map with its structural invariants, its differences against the maps' and without a node that two versions share; `changes` between arbitrary versions of the histories, in both directions, against the difference of the relations, also when a value has another number in the two versions, and the nodes that it reads after one edit; in Python, closure, same generation, a negation and an aggregate vs their definitions (and NetworkX) over random histories, and results per named graph vs SPARQL's `GRAPH` through deletions, moves, merges and history cuts, with the changes between any two versions vs the difference of the definitions |
| Queries by definition | `tests/python/test_sparql_model.py` and `test_cypher_model.py`, with `_sparql_model.py` and `_cypher_model.py` | the answers of random queries on random graphs (every fifth one of Cypher a multigraph) and datasets against two naive interpreters: sections 17 and 18 of SPARQL 1.1 and docs/query.md, word by word, with nested loops and without any plan (4,000 graphs each). They include what a comparison with another engine has to avoid: errors and unbound variables in every place, texts that do not fit their datatype, values that are equal but look different, filters in nested groups, `EXISTS` in expressions, names that come back after a projection or hide others. Standing queries of both languages on random histories with branches, both policies, and `query_history` on histories with merges, against the answer at every version (400 or 500 histories each), and standing Cypher queries with row limits, for queries that run to completion against the row counts of the interpreter. `CHRONOGRAPH_PROPTEST_SEED` and `CHRONOGRAPH_PROPTEST_CASES` give other seeds and numbers |
| Statements | `tests/query_updates.rs`, `tests/query_model.rs`, `tests/tck.rs` + `tests/data/tck/`, `tests/python/test_execute.py` | every writing clause, atomic `SET` (swaps, conflicts), row-by-row `MERGE`, `DELETE` and nulled references, generated IDs, weights, labels, multigraphs, counters, atomicity on errors and determinism of commits; random statements (`CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE`, `FOREACH`, `WITH`, `UNWIND`, `OPTIONAL MATCH`, and at the end named and shortest paths and pattern comprehensions) on random graphs against an independent reference interpreter on map models, comparing rows, counters and the workspace afterwards, failures included (1,000 cases × 3 statements by default; `CHRONOGRAPH_PROPTEST_CASES`, `CHRONOGRAPH_PROPTEST_SEED`); as many random projections whose columns take the names of variables, plain, `DISTINCT` and aggregating, with `ORDER BY`, `LIMIT` and `WHERE` (`EXISTS` included), against the same interpreter; `MERGE` with random nested values, which it finds again after it created them once, or refuses for a null or NaN in them; `MERGE` with everything that a property of its pattern can read of a node or a relationship, in every place and from elements that exist and that it creates, which it finds again on the next row, in the next clause and in the next statement, or refuses because creating changes it; 4,000 random targets of `DELETE` against the same expressions behind a `WITH`, which the check before the statement runs cannot see; the vendored openCypher TCK subset (1,355 scenarios: 1,255 pass, 100 listed with reasons; a negative scenario needs the error the TCK names in its phase, a listed one must fail for its reason, and the runner fails on any change); in Python the binding, its errors, threads and commit IDs |
| Standing queries | `tests/standing_queries.rs`, `src/query/standing/*.rs` (unit tests), `tests/python/test_standing_query.py`, `crates/chronograph-wasm/src/standing.rs` | random queries (up to four clauses and three parts: `MATCH` and `OPTIONAL MATCH` of chains, cycles and joined patterns in every direction, named paths with their nodes, relationships and length, labels, types, property maps, relationships of variable length with and without a variable, `WHERE` with degrees, weights, labels, trails, lists with nodes in them and conditions that raise, some of them after one that few nodes meet and compared with the twin in which they are sure to wait for it, subqueries in every place that allows them (correlated or not, `COUNT` compared with numbers), names that only quotes allow, `UNWIND` of literals, properties, collected nodes and trails, `WITH` that renames, computes, filters, groups, sorts and pages, plain, `DISTINCT` and aggregating `RETURN` with `ORDER BY` (columns that hide variables, aggregates and other expressions as keys), `SKIP` and `LIMIT`, `UNION` and `UNION ALL`) at every version of random branching histories (insertions, deletions, weight, attribute, label and type changes; directed and undirected), each standing query moved under both policies and from the root and compared with a fresh `query` row for row and in order, errors included (180 histories per kind by default; `CHRONOGRAPH_STANDING_CASES`, `CHRONOGRAPH_PROPTEST_SEED`); no rebuild may hide an error that only the update met; the same with row limits around what a fresh query needs, where a version must be maintained after an update exactly if it is after a build, and the rows of every step counted by hand; every scenario of the openCypher TCK that reads, as a standing query that follows a growing and a shrinking graph (`tests/tck.rs`); every change feed from the parent, back to it, from a random retained version and along a timeline against an independent multiset difference of fresh results in the documented order; exact counters of a triangle, of a row of nulls and of cut trails counted by hand, small costs of one edit for every clause, the same costs of nested, distinct, aggregated and paged subqueries and the same number of nodes tried by every kind of lookup on 150 and on 600 nodes, policies and their reasons, every recomputed construct, the work budget, the longest maintained queries on a 1 MiB stack, error fidelity (conditions on partial matches that never complete, errors after a `LIMIT` page and behind the page of a `WITH`, aggregates inside `CASE`), group maintenance, a match moving between groups, `-[]-` with antiparallel arcs and self-loops, multigraphs, sharing between versions (copied nodes equal the unshared ones), lineage and query mismatches; the persistent B+ tree against a sorted map with its invariants; in Python `Counter`-based feeds over exact values, the API, errors, copies, pickling and threads; the WebAssembly operations |
| Multigraphs | `tests/multigraph.rs`, `tests/python/test_multigraph.py` | random parallel-edge edits, single and in batches, vs a model (480 versions, round trips and digests), rejected batches, 300 random merges vs a per-key three-way model, refused single-edge edits, node-removal conflicts, history operations, forged encodings, the library on parallel edges; NetworkX `MultiGraph`/`MultiDiGraph` as the oracle in Python |
| RDF | `tests/rdf_w3c.rs`, `tests/rdf.rs`, `crates/chronograph-core/src/rdf/*.rs` (unit tests), `crates/chronograph-wasm/src/rdf.rs`, `tests/python/test_rdf.py` | the vendored W3C suites (1,430 tests of N-Triples, N-Quads, Turtle, TriG, RDF/XML and RDFC-1.0, none excluded, counts pinned and cross-checked with rdflib) with every parsed input round-tripped through snapshots and every writer; random datasets through snapshots in every format (property test); three random datasets appended in different orders against their union with labels made different by hand; random documents keep their blank node labels (against the same documents with labels that cannot collide); random bytes, entity-expansion bombs, deep XML nesting and corrupted documents fail with positions in linear time and never panic; annotations, named graphs, stable blank node labels, labels of generated blank nodes, minimal re-imports, rejected snapshots, work limits, failed appends, nesting limits (what is written at the limit is read back); RFC 3986 §5.4 resolution, BCP 47 tags, XSD values against the XPath rules, SHA-384 against FIPS 180-4; rdflib graph isomorphism as the oracle in Python (W3C expected results, rdflib's own reading, randomized graphs including RDF/XML in both directions, and its merge of several documents); random graphs and datasets of rdflib converted in both directions vs the TriG that rdflib's terms write |
| SHACL | `tests/shacl_w3c.rs`, `tests/shacl.rs`, `crates/chronograph-wasm/src/shacl.rs`, `tests/python/test_shacl.py` | the vendored W3C SHACL Core tests (98, none excluded) and SHACL-SPARQL tests (23, none excluded; counts pinned and cross-checked with rdflib; report graphs compared by isomorphism after the suite's filtering), each also validated incrementally from an empty version to the full data and back; 24 random branching histories of 30 versions against a fresh validation of every version, moved under both policies and from the root; paths, nested shapes, targets, the class hierarchy, policies, budgets, exact counters, sharing between versions, named graphs, reports and ill-formed shapes graphs; edges that are no triples, on which validators and reasoners moved along random histories must fail where new ones do; `changes` between arbitrary versions of the histories against the multiset difference of their results, and the nodes that it reads of 5,000 results after one edit (`src/tests.rs`); a reasoner's entailments at every version of 6 random histories of data and axioms, both profiles and policies, against the materialized snapshot and against a new reasoner, an axiom of every kind that the shapes see only by entailment, and the focus nodes and work of an update among 2,000; 800 random queries with pre-bound variables, half of them with triple terms, against the Recommendation's definition by values insertion, 600 along histories against a fresh validation, 900 along histories with edges that are no triples and terms at the limit of nesting, where updates must fail like new validations, 600 paths whose steps may be empty between values, constants and variables, against queries with `VALUES` and along histories in which nodes come and go, and what `LIMIT`, `MIN` and `MAX` choose among terms that are equal for `ORDER BY` in 400 random graphs against a sorted list of all solutions (`src/sparql/prebound.rs`), the dependencies that no path shows by hand, and the counted work of queries, which stop when they have their answer; 150 random sets of recursive shapes against a model of the greatest solution, 60 of recursive property shapes against a search, long ways, and nodes with many values in linear work; 200 random nested shapes with queries that signal failures, along histories, against a model that checks everything, and 200 with two sets of names for their blank nodes, on data with edges that are no triples; pyshacl as the oracle in Python (60 random graphs, 2,553 results as multisets; 40 with queries, 926 results as sets; the changes between versions vs the difference of its reports; the results inside of `sh:node` vs its `sh:detail`; entailments vs its validation of owlrl's closure) and random histories; focus nodes per shape and results per severity against a new validation of every version, `check` against validations with `sh:targetNode`, `explain` against validations of the shapes inside, and imports against one document with all of them |
| Regular expressions | `crates/chronograph-core/src/regex/tests.rs` | XPath `fn:matches` and `fn:replace` examples, XML Schema classes, flags (case variants, multi-line anchors), rejected patterns with positions, linear-time matching of adversarial patterns, nesting limits on a 64 KiB stack, patterns that would take gigabytes or hours, the positions that a replacement holds while matches are not certain and the characters that it reads, counted, and random patterns against an independent backtracking matcher (match, extent, groups and every replacement, with and without room for such matches), also with loops over empty matches and line anchors against a search per match |
| Ontologies | `crates/chronograph-core/src/ontology/tests.rs`, `crates/chronograph-wasm/src/ontology.rs`, `tests/python/test_ontology.py`, `tests/python/test_alignment_eval.py` | every covered RDFS and OWL 2 RL rule on a minimal example and nothing without its premises; excluded rules, named graphs and generalized triples stay out of the results; the data values of literals, and the rules of table 8 to the letter next to the reasoner's on random ontologies, also where axioms use `owl:differentFrom` like any other property; class-level subsumption and satisfiability case by case, on random ontologies of four classes and three properties equal to a naive fixpoint over the same rules, and true in every model of up to two individuals and in random models of up to four; explanations as well-formed derivations naming the rules; incremental reasoning equal to fresh reasoning (every relation, the triples, the unsatisfiable classes and the inconsistencies) at every step of random histories under both policies and profiles, also moved from the root; `changes` between arbitrary versions, siblings included, against the difference of what the reasoners list, and the nodes that it reads after one triple; normalization and ISUB values computed by hand, deterministic tie-breaking, the generator's reference alignments recovered; exact repairs equal to an enumeration of every subset of small alignments, greedy repairs coherent and maximal; provenance through RDF round trips and the taxonomy; unions in time proportional to the triples; owlrl 7.6.2 as the oracle in Python (the RDFS and OWL 2 RL entailments of 150 + 150 generated ontologies, their inconsistencies, the types of fresh individuals of each class against the class-level reasoning, the changes between versions against the difference of its closures, and 80 ontologies with literals, whose values a model in Python's numbers and times gives); the evaluation on public data scores the documents of the archives whose digests its report names, whatever else an earlier run left in the directory |
| SPARQL | `tests/sparql_w3c.rs`, `tests/sparql.rs`, `crates/chronograph-core/src/sparql/*.rs` (unit tests), `crates/chronograph-wasm/src/sparql.rs`, `tests/python/test_sparql.py` | the vendored W3C tests of SPARQL 1.0 (all 484 pass), the query and update tests of SPARQL 1.1 (all 524 pass) and those of SPARQL 1.2 (all 271 pass, one with the two values that SPARQL 1.1 defines), counts pinned and cross-checked with rdflib: the variables of a result, solutions as multisets up to blank node renaming, order under `ORDER BY`, graphs by RDFC-1.0 isomorphism, datasets after updates; terms of one value in every kind of order; equal rows in equal order for equal content built through different histories; the ordered results of 2,000 generated queries, pinned as the evaluator gave them that wrote whole tables; the quads that `LIMIT`, `ASK` and `EXISTS` read, pinned for 42 queries, and for 600 random groups every answer that stops early against all solutions; every form of a pattern and of a path with every choice of given ends in every kind of graph, where an edge that is no triple comes after the first answer, and 3,000 random patterns and paths with every `LIMIT` against a model that reads edge by edge; patterns with nested triple terms, reified triples and annotations, alone, in `OPTIONAL` and in `EXISTS`, against a search that tries every triple for every pattern, and in merges of graphs; the index of predicates that follows random histories (merges, reverts, versions asked in any order) against the one of a fresh copy, with the answers and the plans; the shorthands against their long forms, the functions of triple terms and their order; random texts, which must be read or refused; annotations as reifier triples, named graphs, `FROM`, paths, `REGEX` and `REPLACE`, options and errors; patterns on 2,000 random snapshots with edges and attributes that are no triples against a model of what fits them, and on 3,000 more with terms from the text, `VALUES`, `BIND`, parameters and `EXISTS`, some of them the text of a key, against a look at every edge; `MINUS` against its definition on random relations with unbound variables; joins, `OPTIONAL` and `MINUS` of random tables that bind up to 32 different sets of variables against their definitions, in order, and the pairs of solutions that they compare, pinned; `IN` and `NOT IN` with 400 random lists of terms of every kind, variables and expressions against a walk over the list with `=`, and how often a long list is looked at, pinned; insertions, `MINUS`, `DESCRIBE` and paths with `?` in time proportional to their items; random updates against a set of quads (the content digest of loading the result, with blank nodes, annotations and copies of structures) and, on graphs that hold more than RDF, against weights, attributes, isolated nodes and foreign edges that must stay; blank nodes and annotations in updates against hand-built datasets, atomicity; written results read back, documents of other programs, damaged and nested ones; `SERVICE` with a second snapshot as the service against one query over both graphs, and in updates against a named graph, on random data, the requests word by word, `SILENT`, errors and cancellation; `LOAD` against `append_into`; rdflib's SPARQL engine as the oracle in Python (700 generated queries compared as multisets, 250 with triple terms on a copy of the data that describes them with RDF 1.1, 250 generated update requests compared as datasets, also on graphs with weights and attributes, each documented rdflib deviation pinned) |
| Repositories | `tests/repository.rs`, `tests/repository_holes.rs`, `tests/python/test_repository.py` | commit IDs equal for equal histories and distinct otherwise; store and load of random histories across handles; loaded branches merge; compare-and-swap refs; refs looked up while others create, replace and delete them under this and other spellings, at every step of a look; everything that one can do with a ref beside everything that there can be of another one (the ref, its lock, the files of an interrupted writer, an empty directory, a writer that finishes or gives up), for names above and below it and in other spellings, against a model of the rules (about 6,000 combinations); refs that exclude each other created by writers that start together; deletions that take seconds on Windows, and rights that are missing there (`src/repo.rs`); 6 threads × 15 concurrent publishes and 6 × 12 serializable increments with no lost update; 4 processes × 12 updates and transactions; every corrupted object detected; push, fetch, pull, clone and divergence; stale locks and timeouts; random histories with merges of merges moved between two repositories, by directory and over HTTP, with refs that move, handles that forget and collections: stored commits, refs, logs, ancestry and `revert` of every kind of commit against a model; the IDs of all other commits and the objects that 0.4 stored, byte by byte; merge IDs against `hashlib` and the documented encoding; histories with merges in which objects are missing, cut short, changed in one bit, empty or directories: `verify` names exactly these, and `repair` brings back every byte that its source has and reports the rest; writers with clocks of their own that publish to one ref with `times="move"`, against the latest time that was asked for so far and a repository without times; garbage collections equal to a model of the documented rules, against each kind of writer in every order of up to two thread switches and stopped at every step (`src/repo/gc.rs`; on Windows, where files take ten times as long, one order and one step in three), also when a whole pack comes after the packs were listed, and on a disk that takes no new pack, and with threads, processes and HTTP clients at work; packs read and written by a second implementation of the format, damaged and cut at every place, the pack in bytes of `docs/format.md`, and `pack`, `repair` and `gc` on packs stopped at every step and in every order with writers and readers (`src/repo/packing.rs`); with `CHRONOGRAPH_TEST_PACKS=1` the tests of repositories pack after every step; every public function of a repository, and pushes to a server, where the parent of the tip is lost, or a copy of a commit is damaged, cut or empty with an intact one elsewhere, in the trash or nowhere: the results are the same with packs and without them, every exception is listed with its reason, and every call has a time limit |
| Replication over HTTP | `tests/remote.rs`, `tests/python/test_repository.py` | clone, push, fetch and pull with equal commit IDs; divergence and merge; tokens; 4 threads × 5 pushes and 3 processes × 5 pushes through one server with no lost commit; 16 rounds of 8 simultaneous pushes, each with exactly one winner and `NotFastForward` for the others; objects above 1 MiB through `100 Continue`; a full server (64 silent connections) answering `503 Busy` and a waiting client getting through by retrying; requests counted per connection, over `http://` and `https://`; 64 idle clients that make room for others; connections that end before, during and after the next request, or that a process, a pickle or a stopped request must not share; random pushes, pulls, merges, deletions, `gc` and `pack` between three repositories, over `http://`, `https://` and directories, against a model of the refs and of what the check is asked; pushes through a proxy that breaks off at random places while others push on top, which must say what is true; malformed, oversized, unauthenticated and hostile raw requests (bad request lines, header floods, path traversal, forged and orphaned objects, chunked bodies, oversized lists) refused before their bodies are read; a server that lies about a history, also about what a merge merged; listings of histories with merges in few pages; a server with a damaged repository, and one that a damaged repository is mended from; `https://` through a proxy with TLS, certificates that are refused before anything is sent, and proxies that say nothing; a server whose check refuses, fails, takes longer than the client waits, sees the ref move meanwhile or is all that still refers to the server, also with shapes from the command line, and what such a server keeps in memory; clients and servers that do not know merges; scripted servers for early answers, ignored `Expect`, `503 Busy` and dropped connections (retried, given up after five attempts); the command-line server |
| WebAssembly | `crates/chronograph-wasm/src/{json,convert,stream,tests}.rs`, `crates/chronograph-core/src/savepoint.rs`, `tests/wasm/smoke.mjs` | natively: a strict JSON reader (everything RFC 8259 rejects, duplicate keys, depth), exact values across the tagged forms, of which a number is refused wherever an object belongs, RFC 4648 base64 vectors, every operation end to end, atomic edit lists, rejected requests leave no handle and no trace (whatever a request got to before it failed, all later answers are those of a session that never saw it: versions, digests, sizes, modes and work counters), every truncation of a request answered with an error, all 164 algorithms with their documented arguments, minimum-cost flows against an exhaustive search, the analytics indexes after every step of random histories against computations from scratch, exact rationals as `p/q` strings and linear programs, results equal to direct core calls with the Python defaults, all 38 generators; on the real `wasm32` module under Node.js: the export protocol, memory growth inside a request, the single-threaded fallback of the parallel algorithms, `BigInt` weights, `-0`, NaNs with their sign and payload and tag-like keys round-tripping through the JavaScript wrapper, everything without an exact form refused, objects, Maps and modules of other realms taken, incremental indexes and errors, and the bits of floating-point results against the digests (`tests/wasm/parity.json`) that `tests/python/test_alg_extra.py` checks natively on every platform |
| Playground | `tests/wasm/playground.mjs`, `tests/site/playground_browser.mjs` | the logic on the real module under Node.js: numbers, IDs and keys unchanged from the form to the engine and back, results shown as they are and every shown value read back as itself, bit by bit, guaranteed bounds rounded up, every algorithm with the arguments that the page proposes, also for one selected node, for two and for the same one twice, and in a graph that has only one, the marks of flows, cycles and dominators and of what a query returns, no mark on an edge that the graph lacks or for a text that equals an ID, numbers for nodes from exactly those algorithms whose names in the result follow when the nodes get others, what every kind of live index draws against the algorithms of the library, also after a commit, what a merge keeps for each choice about its conflicts, free places for new nodes, lines and labels apart at every angle, thousands of random lists of staged edits against an engine that gets every edit in a commit of its own; the built page in a headless browser through its own controls, with what a commit holds read back from the downloaded file: IDs and keys with spaces, line breaks and quotes, infinities, files that arrive late after every kind of edit and every form that was refused, an index that survives a mistake, every kind of index built and moved, conflicts settled with a side or a value of one's own and shown anew when a branch has moved, a computation and a query that are stopped with the history, the index, the marks, the selection and the staged edits as before, clicks, samples and files that wait or are refused while something runs, the six formats of RDF opened and saved with the statements written by hand, files with an error at its line and column, statements that are left out, graphs that are no RDF, answers, errors and marks that go with the run that they belong to, proposed arguments that can be run whatever has been run and viewed since, without a graph that stays behind, new nodes in sight on canvases of any size and after others of their names, a view of the whole graph that stays one after other graphs, sizes and keys, parallel edges, a random session of edits that are staged, unstaged, committed, reverted, merged and checked out, compared after each step with a second engine, loops, flows, everything from the keyboard alone, accessible names, widths of 320 to 390 pixels, no request off the server |
| Interactive demo | `tests/site/demo_browser.mjs` | the built page in a headless browser: versions, scenarios and paths chosen from the keyboard alone, the focus kept, names and roles, widths of 320 to 390 pixels, no request off the server; every path and distance that it shows, in every version, against Bellman-Ford on the edges of the version |
| Ontology Studio | `tests/scripts/test_ontology_studio_data.py`, `tests/python/test_ontology_studio.py`, `tests/wasm/ontology_studio.mjs`, `tests/site/test_build_site.py`, `tests/site/ontology_studio_browser.mjs` | the data generator (same seed, same bytes; the committed bundle is its output; the manifest against the documents); the bundle read by the installed package (the deliberate errors make exactly their classes unsatisfiable, the exact repair removes exactly their correspondences, the validator finds exactly the injected case errors, the curators' merge conflict and semantic conflict, SPARQL equal to SHACL; seeds 1–3 too); the application logic on the real module under Node.js (every index that followed the history equal to a fresh one; SHACL, Datalog and SPARQL agreeing; SPARQL variables of any name; texts that only begin like literals; query parameters as exact as literals, and answers that keep the type of a number; lossless exports, whose figures agree with the lines of the text and the document read back, whatever a reifier leads to; conflicts, repairs and decisions of a curator that are ones about a version, and write nothing once the branch has moved on or anything has been said since; annotations of every kind of term, whose values are the engine's wherever they are kept, in rows, the score, the repair and the export; what a decision writes and takes along, and how many statements about an axiom its row leaves out, against the lines of the text, which read back as the version; resolutions of a triple in every pair of different states, which keep all of one side; a pair that is two correspondences, rejected in either order; the examples about diagnoses and curators against searches of their own; random commits, merges and undos against sets of triples, whose terms are the nodes; the names of every version against its content; what a merge made unsatisfiable, against fresh reasoners on the two versions that were merged; with every engine call failing once, a commit or a resolution is recorded whole or not at all and no handle stays behind); the site build ships the page offline; the built page in a headless browser through its own controls: what it shows when an action fails, what a row leaves out before its correspondence is rejected, literals that look different where they are, the focus after every control, every view on the width of a phone, no request leaving the local server and an audit of accessible names ([Ontology Studio](ontology-studio.md#tests)) |
| Resilience Lab | `tests/python/test_resilience_lab.py`, `tests/site/resilience_lab.mjs`, `tests/site/test_build_site.py`, `tests/site/resilience_lab_browser.mjs` | the example against the installed package: every evaluation recomputed, stratified estimators by enumerating every sample, recovery chains and plans against states built from scratch, the best portfolio by enumeration, minimum cuts by enumeration, multicommodity flows against the arc formulation; replays: years with the mean of a compound Poisson sum, the network of every day of overlapping events built arc by arc from the events' actions, `as_of` on every day, goods that are a maximum flow no residual cycle can make quicker, courses equal to following every event on both networks; budgets and scales that make no report are refused, and the command line has every parameter of a report; undamaged networks of many seeds that serve everyone, in every quarter; the change sets of the quarters and of the plan's projects, which lead from either version to the other; rates that are a threshold by definition, against exact fractions; both planners' evaluations and merges counted from outside; no standard error where a stratum has one event; a search that stops early, whose bound a complete one proves; the playback logic under Node.js on a report small enough to check by hand and, before a deployment, every event and year of the real one; reports of small networks with other parameters, which the page's tests take as well (`tests/site/lab_reports.py`): numbers in every view, no loss before the first event, the losses of the report at the end; the sentences about a report, which say no more than it proves: of a search that was skipped or stopped, a sample that leaves strata out, the events that have goods, and the place of a year among one, twenty or ten thousand; the built page in a headless browser: it plays by itself, pausing stops all motion, keyboard and pointer move the time, figures equal the report's, those that the annual chart draws, too, the map has the lanes, depots, plants and capacities of the network whose goods it shows, damage looks as in the legend, both networks, the list of events as one stop for Tab, the focus after every control, reduced motion, every view on the width of a phone, accessible names, no request off the server ([Resilience Lab](resilience-lab.md#watching-it)) |
| Documentation site | `tests/site/test_build_site.py`, `tests/site/docs_browser.mjs`, `tests/python/test_api_reference.py` | every link and anchor of the built pages resolves and every page can be reached from the first one; the pages fit 360, 1000 and 1440 pixels, links land below the header, the menu, the lists and the search work from the keyboard and offline, and results that come late, or not at all, open nothing over a page on which the reader has gone on; the API reference has every public name of the installed package with the description it shows in Python and the parameters and defaults that its functions, methods and constructors take, and a type leads to its own description, not to a namesake of another library; the deepest source page of the Rust API finds its fonts, styles and scripts, also when rustdoc ran on Windows |
| Documentation and types | `tests/python/test_docs.py`, `tests/python/test_typing.py` | every `python` block of the README, of these pages and of the page on PyPI runs; the error tables have every error of the core and every exception of the package; the FAQ names every index with the versions it can move to, tried out; every `stats` dict has the keys and types of its `TypedDict` in `chronograph.typing`, and every value of its literal types is accepted, another refused; objects that stand for numbers are taken and refused by `mypy --strict` as by the library |
| Numbers in the documents | `tests/scripts/test_documents.py`, `tests/site/test_build_site.py` | every decision that a page, the changelog or a comment in the sources refers to has its entry, and the entry the number that is written there: on GitHub, which counts the items of a list itself, because the entries stand in order (`python scripts/decisions.py --sort`), and on the site in any order, where every reference leads to it; no line of the changelog's current section or of the log is there in two versions, as a merge that keeps both sides leaves it; the number of mutation controls is that of the catalogue, and the counts of the openCypher suite are those of the vendored files |
| Icon | `tests/site/test_build_site.py`, `tests/site/browser.mjs` | every page of the site names the icon for tabs and home screens, shows it beside the name and offers a picture for shared links, and all of these files are there; the pictures carry the digest of the current drawing; the Rust API names its address on the site; no page makes a browser ask for `/favicon.ico` |
| Constellation | `tests/site/constellation.mjs`, `tests/python/test_constellation.py`, `tests/site/test_build_site.py`, `tests/site/constellation_browser.mjs` | the orbits against Kepler's laws, the links against the definition of 25 degrees and the events against the closed form of the network; one event stream in JavaScript and Python, byte for byte; every link of versions of the present, the past, branches and branches of branches against a replay of the events, and their routes against a separate Dijkstra; every version by its number, also those that share a microsecond, branches from them, and the count of versions of each line; the recorded latency at every version; the same tables whether they follow or are computed anew; a table that is refreshed now and then, watched and looked up later, against one from scratch for its moment whose ways are followed through the current links; the same display and the same branches for a version, whichever way leads to it, and the same after its branch has gone; what a failure means for the cities, from each source and in each mode, against that Dijkstra; old tables and how many cities they cut off at every quarter of a second of a minute, one list for JavaScript and Python, however often one looks and where a version outlasts several of them; bounded memory and no handle left behind; the page's worker in a thread, with random commands that do not wait for its frames, against a model of what they mean. In a headless browser: the network starts by itself and commits thousands of versions per second, the globe is drawn and moves, the three modes, rewinding in each of them, single versions, a storm on a branch, keyboard, small screens, reduced motion, commands before the engine is there and commands that cross the frames of a slow worker, no graphics card, no WebGL, offline use |
| Side by side | `tests/site/beside.mjs`, `tests/site/beside_browser.mjs` | what closing each road of three towns changes, by hand and on the engine, place by place, and for a part of them against a third computation that shares nothing with the two; also with roads closed before; no handle left behind; in a headless browser: the two sides at work, the same answers for 17,926 roads and the same picture, a fraction of the time, roads chosen and closed by pointer and keyboard, pausing, other towns during a run, widths of 320 to 760 pixels, accessible names, no request off the server |
| Benchmarks of the demos | `tests/site/demo_benchmarks.mjs` | `scripts/bench_constellation.mjs` and `scripts/bench_ontology_studio.mjs` on the engine under Node.js: a repetition count or a duration that is zero, negative, missing or no number is refused before anything runs; a repetition whose figures are not all finite and positive, or that fails, leaves an earlier report as it was; both print the median of two, three and four repetitions. Constellation's run compares the last tables of every phase, and the versions of the past that it opened with their times and links, before they are released: a wrong latency or route in any one of them, the version of another moment, the table of another version and a lost event end it. The Ontology Studio's run compares whole answers of the reasoners, validators and standing queries, those of the fresh indexes that it timed among them: another triple, class, inconsistency, row or field of a validation result in the same number of them ends it, and so do the columns or the rows of the standing query in another order. The comparisons are not part of any figure |
| GPU kernels | `crates/chronograph-gpu/tests/gpu.rs` | breadth-first levels, shortest paths and components equal to the CPU functions, PageRank within 1e-5 (L1) of the CPU, on random directed and undirected graphs with isolated nodes, self-loops, zero weights and several components (1 to 20,000 nodes), at the default grid width and on two-dimensional grids; unknown nodes, invalid arguments, the 32-bit distance bound and empty graphs; the vertex index of chosen workgroups of the largest grids (up to 2^32 − 2 nodes) equal to 64-bit arithmetic; run on the local GPU (Vulkan and DirectX 12) and on Mesa lavapipe in CI |
| Standing SPARQL | `tests/standing_sparql.rs`, `tests/sparql_w3c.rs`, `tests/python/test_standing_sparql.py`, `crates/chronograph-wasm/src/standing_sparql.rs`, `tests/wasm/smoke.mjs` | 360 generated queries over 14-step branching histories and 80 error histories of 12 steps (one in four without optimization), both policies, steps and jumps against fresh ordered answers. Feeds compared by cancelling occurrences in fresh results, every vendored W3C SELECT and ASK evaluation over changing inputs, and Python vs rdflib. Exact work, sharing, limits, ordering, rollback and WebAssembly feeds. |
| Threads | `tests/threads.rs` | concurrent branches and queries, `Send + Sync` |
| Cancellation | `tests/cancel.rs`, `src/cancel/tests.rs`, `src/{once,remote,repo/gc}.rs` (unit tests), `tests/python/test_cancellation.py` | edits, statements, index updates, kept values and repository operations stopped at every single poll, one after the other, and what is left compared with an operation that was not stopped; nested tokens, other threads, the panic hook; one call of every family of functions ended by a timeout, seven at once by one token, and Ctrl+C in processes of their own during computations, conversions and waits, also with handlers that use the library; importers stopped with rows staged; blocks of tasks, generators and threads; the lateness of every function with `scripts/bench_cancellation.py` |
| Properties | `tests/properties.rs` | proptest version trees vs model oracles (see below); quick subset in every run, 1,000 + 1,000 histories in `full` |
| JSON-LD 1.1 | `tests/jsonld_w3c.rs`, `tests/jsonld.rs`, `tests/python/test_jsonld.py`, `tests/wasm/smoke.mjs` | [W3C toRdf, fromRdf and compact](rdf.md#conformance-and-verification) (449, 53 and 234 tests, counts pinned, 33 exclusions for 1.0), independent JSON comparison and dataset isomorphism, exact error codes, scoped and offline contexts, numbers, JCS, cyclic and growing contexts, nesting, cancellation, malformed and mutated documents, generated graphs read and written by rdflib |
| Controls | `tests/controls.rs`, `tests/repository.rs`, `tests/remote.rs`, `tests/without_history.rs`, `tests/sparql.rs`, `tests/standing_sparql.rs`, `tests/jsonld.rs`, `tests/merge_rules.rs`, `tests/query_history.rs`, `crates/chronograph-core/src/{adjacency,tests,bigint,algorithms/ordered/tests,rdf/tests,regex/tests,sparql/places,ontology/tests}.rs`, `crates/chronograph-wasm/src/{stream,tests}.rs` + `scripts/mutation_controls.py` | 413 deliberate mutants, each caught by a named test |
| Stress | `tests/stress.rs` | 1,000,000-commit drop, 100,000-vertex chain traversals and 250,000 nested merges (searched by `revert`, then dropped) on 256 KiB stacks in child processes |
| External algorithm | `crates/chronograph-ext-example/tests` | public extension API on branches and deletions against fresh builds and an independent count; retained empty, reweight-only, one-edge and node-removal siblings of a 20,000-node base share or copy only the degree histogram, and one edge copies all of a histogram of 512 degrees, as the guide says; failing user algorithm |
| Algorithm library | `tests/python/test_alg_*.py`, `crates/chronograph-core/tests/library_*.rs`, `crates/chronograph-core/src/algorithms/hashing.rs` (BLAKE2b vectors) | more than 300 static algorithms against NetworkX's pure-Python implementations (exact equality where NetworkX is deterministic: WL hashes, planar embeddings, Kuratowski subgraphs, Kernighan–Lin, label propagation, triadic census, PageRank, generators), brute force (orderings, colorings, subsets, permutations, Hamiltonian paths, treewidth, feedback arc sets, Tutte evaluations), exact rational arithmetic (resistance distances, assortativity, Kemeny's constant, spanning tree counts, assignments, Laplacian eigenvalues by Sylvester's law of inertia), the enumerated distribution of the random graphs with attachment by degree and of the regular ones, an independent Jacobi eigen-solver and Taylor-series exponentials (spectra, communicability), the push algorithm's error bound and closed forms |
| NetworkX backend | `crates/chronograph-core/src/algorithms/ordered/tests.rs`, `tests/python/test_networkx_backend.py`, `scripts/networkx_suite.py` | searches in the order of given neighbor lists against their definitions and brute force; each of the 247 offered functions with and without the backend for random graphs (directed or not, multigraphs, self-loops, isolated nodes, nodes of several types, every kind of weight, empty and with one node), as a graph and as a version: type, keys, order, values, warnings and errors; the same with values of every kind for each argument in turn; each refusal against what the page says of the function; graphs that are changed between two calls in every way that NetworkX knows, and copies, pickles, views and subclasses; interrupted conversions and iterators; threads; the garbage collector; the lists of the page against the registered functions; that `import networkx` loads nothing heavy. NetworkX's own tests run with the backend, and `scripts/networkx_suite.toml` has their numbers and each one that has to fail, with the reason |
| Python | `tests/python/test_*.py`, `acceptance/test_public.py` | the installed package: API and validation, exception classes and pickling, policies and directions with a pure-Python Dijkstra and union-find oracle over random histories, merges with a pure-Python three-way oracle, the 0.3 indexes and algorithms against pure-Python definitions and NetworkX, content digests recomputed with `hashlib`, persistence and corruption, NetworkX interop with NetworkX as an independent oracle, random Arrow tables (every type, slices, chunks, small batches, bad rows) vs a graph that is filled row by row and random snapshots vs what PyArrow reads from their tables (`test_arrow.py`), data frames of Polars and pandas, random columns of Python and NumPy objects vs a model that reads cell by cell, and with an object of another type at a random place, threads (also free-threaded), every documentation example; every signature of the API reference called with arguments made from its annotations, then with values of other types, numbers beyond both ends of their type, numbers and texts of subclasses that override every method, objects with only one of the methods that make a number, compared with the annotation, objects whose methods raise, and mappings and sequences that make all their values in one object, and every annotation resolved at run time; an object of every class copied, and pickled with every protocol; the independent acceptance contract |
| Scripts | `tests/scripts/test_*.py`, `tests/python/test_bench_*.py`, `crates/chronograph-bench/src` (`cargo test`) | the verification gates: zero executed or entirely skipped tests, unrecognized summaries, unexplained skips, wrong contract totals and missing or short campaign counters are INCOMPLETE while recognized platform skips pass; a command that hangs, one that ends and leaves behind a process with its output or with nothing but its errors, and a process that cannot be ended all give their result at the time limit, with the output until then, and the next step runs; a run that is ended in the middle of a step ends the processes of the step; a check that hangs ends as an error with nothing of its commands left, although its thread goes on and tries to start more, and no command of the scripts starts without a limit; runs that start in the same second, of a profile or of a benchmark, have directories, summaries, logs and artifacts of their own; a mutant that prints a failure and then loops is not caught; the benchmark report refuses runs whose records lack an oracle comparison, cover fewer vertices than their verification mode promises (all for smoke and standard, a labelled sample for target) or were not verified at all, documents that do not match their slot (seed, policy, method, repetition), changed generators, missing, truncated or reordered records and different plans of the same shape, and before/after comparisons across seeds, flags, machines or plans; the harness refuses, with the usage and before it generates anything, unknown `--verify` modes and methods, counts of 0, cohorts of another kind of plan and flags that a command does not read, calls a campaign of the indexes verified only if every result was compared, plans exactly the requested number of edits, and records the same plan fingerprints for every method; the default generator `gen-v2` reaches the requested number of logical edges on every workload in both directions and fills every requested edit or reports the scenario as infeasible while `gen-v1` stays reproduced exactly, and the reports print every workload's actual edge count and every cohort whose scenarios have fewer edits than declared; retained bytes per sibling do not change with the size of the harness's records (identical handles, records of 10 bytes and 100 KB); the process live peak covers an earlier, larger cohort and the setup, and reports refuse a process peak below a phase peak; methods A, B and C materialize the same changed distances (improved, newly unreachable and newly reachable vertices) and component labels (merged and split components), a wrong list is an oracle mismatch, and reports label raw data without matched materialization and refuse unverified or mixed materialization; the Python end-to-end report refuses failed, missing, stale or unverified processes, other plans, limits and policies, and pairs methods by repetition and scenario; the Python end-to-end benchmark destroys every scenario's result in its drop phase (with fake library objects, at most one scenario's index, snapshot or distance dictionary is alive besides the base version's, for any number of scenarios) and verifies the distances copied by the first scenarios on every vertex, and its report labels raw data that retained every result and refuses copies beyond the verified scenarios or processes of both kinds; the index benchmark summary lists the problems instead of speedups after a failed, missing, foreign or unverified process (warm-ups included) or a document that did not measure its slot; the benchmark, index and Python drivers refuse settings without a measured repetition (zero or negative repetitions, negative warm-ups, empty selections, no time for a process) before building anything, and so do the benchmarks of the linear programs, the conversions and the cancellation (unknown, repeated or no parts, counts below one, timeouts that the library refuses, graphs without room for their edges), with an earlier report as it was, which only a run with a result replaces, and the reports refuse runs without a measured process or with empty cohorts; every report that is made from saved files refuses them after any change since the run, or when their digests are gone, and in all runs, also older ones without digests, numbers that no process can have measured or that contradict others (times and their sum, sizes and shares, counts, modes, versions, the graph, the work of another repetition); the benchmark of the conversions ends if the tables of two ways differ in a name, a type, the order of the columns or rows, or a value; the memory pilot estimates the requested sibling count (not its own 3), applies one common retain limit to all methods and workloads, honours smaller explicit counts and refuses a base or a single sibling over the cap; the library benchmark's tolerance check rejects NaN, infinite and non-numeric scores on either side and in any key order, and its structural checks reject orders with repeated or missing nodes, forests with repeated, foreign or reweighted edges, cycles or unspanned components, matchings with a node matched twice or a non-edge, and groups listed twice or with a repeated member, while valid alternatives of equal optimal weight pass; it reports a run only when each of its two processes ran with its number of threads, with the profile and the seed that the report names, both with the same build of the library in the same environment, and when both measured the same cases on the same graphs, all of the selected ones and at least one, with every repetition and equal results, and the adjacency view of the same graph in positive times, and refuses a `--only` part that names no case; the checks of the built packages refuse another name, version, license, tag or link than the project declares, a file name with more tags after its tags, each file of the inventory when it is missing, repeated or not that of the repository, any other file, an extension module for other tags or a second one, a `RECORD` that differs from the files in a name, a digest or a size, lists one of them twice or has a row that is not of three fields, records that are not UTF-8, bytes before or after the archive, compression methods that not every installer knows, and a description with a relative link, and the generator of the notices a vendored suite that they do not list; the scripts that refresh the W3C suites replace them as a whole, from a clone whose files are those of its commit, or leave them as they are after a wrong or incomplete source and an interruption at any point; the full profile audits the lockfiles of the root, benchmark and GPU workspaces and inventories their licenses with workspace attribution, and a failing workspace or a Cargo.lock outside them fails it; the license gate passes only reviewed SPDX licenses and exceptions (one approved alternative suffices, every part of a conjunction must be approved) and refuses unknown, `LicenseRef`, copyleft-only and malformed expressions; the jobs of CI run every part of the full and the dist profile on Linux and those that can have another result there on Windows and macOS, none twice on a system, with every wheel family on every OS/architecture and every tested version on Linux x86_64 and Windows, and they are no more than GitHub runs at a time; the runner of unit tests in several processes finds the tests that unittest finds and gives their outcomes, counts and skip reasons, keeps a class that prepares something in one process unless the class allows more, and goes on after a process that breaks down, whose test is an error; the runner of `cargo test` starts the programs that cargo would start, side by side, shows what each has printed in one piece, names those that fail and runs the others; the bodies of the functions of a Rust source are found whatever its texts, characters and comments contain, each mutant gets its own body, a mutation that is not within one has a build of its own, and so has a mutant that does not compile with the others |

No test compares the library only with itself: oracles are Bellman-Ford, Edmonds–Karp, plain-map
models, reference traversals, definitions evaluated by brute force (deleting elements and
recounting), an independent union-find, independent three-way merge models, Python's `hashlib`,
NetworkX, rdflib, pyshacl, owlrl and the W3C test suites, all in test code.

## Property campaign

`tests/properties.rs` generates shrinkable histories (`Branch { parent, commits: [[Op]] }` with ten
edit kinds — single and batch edits — weights including 2⁶⁴ − 1, and a name space larger than the
node set so that many edits must fail). A model-only simulator decides every expected outcome,
including the error kind of failing edits; histories are filtered to at least 20 successful
edits. After every commit the campaign checks:

- content and atomicity of failing edits;
- distances and witnesses of three indexes advanced along the branch — conservative forward,
  dynamic forward, dynamic reverse;
- connectivity (conservative for undirected lineages; dynamic, weak for directed ones);
- strong components and a maximum flow (directed lineages) or triangles, core numbers and a
  maximum flow (undirected lineages), all with the dynamic policy, against the model;
- every one of these indexes again after a jump straight from the root;
- a canonical serialization round trip;
- `A diff A = ∅`, inverse diffs, monotonicity under insertions and the absence of component splits.

After each branch it rechecks a retained ancestor or sibling and merges the branch tip with it in
both directions, comparing the result (or the conflict) with an independent three-way model. Every
index of `ours` is then advanced to each successful merge commit and checked like any other
version (counted as `merge_index_checks`); the indexes of `theirs` advance to it too when `theirs`
is an ancestor of `ours`, and must refuse it with `NotDescendant` otherwise (`merge_rejections`).
`indexes_advance_to_a_keyed_multigraph_merge` covers a keyed multigraph merge that lowers a
projected weight and inserts a projected edge at once, for both graph kinds.

```bash
cargo test -p chronograph-core --test properties                                   # quick: 64 + 64, fixed seeds
CHRONOGRAPH_PROPTEST_CASES=1000 CHRONOGRAPH_PROPTEST_SEED=20261221 \
  cargo test --profile release-tests -p chronograph-core --test properties -- --nocapture   # full campaign
```

The 0.3 run of the full campaign (`scripts/verify.py --profile full`, seed 20261220, release
build, Windows) checked 2,000 histories with 40,182
commits: 35,720 dynamic incremental repairs (217 dynamic rebuilds), 19,891
incremental strong-component updates, 20,276 triangle and 20,276 core-number updates, 32,197
max-flow updates, 30,688 merges and 7,456 merge conflicts, without a discrepancy. (The 0.2 run with
seed 20261221 checked 40,192 commits.) A failure writes the seed, a replay
command, the minimized history (with parent selectors) and the expected/actual discrepancy to
`build/evidence/proptest-failures/` (ignored by git). Reductions found against a mutant are
promoted as `regression_reduction_*` tests.

## Mutation controls

`python scripts/mutation_controls.py` copies the sources to a temporary directory (the checkout is
never modified), and requires each named test to pass there without a mutant and to fail in its mutant.
`--match symbols.rs` runs only the mutants whose name, file or test contains the text.

All mutants share one build. To compile the library takes half a minute and to run one test half a second, so a build
for each of them took three hours. A function that a mutation changes gets a second body, with the defect, and the
environment variable `CHRONOGRAPH_MUTANT` says which mutant a process is:

```rust
pub fn at(&self, target: &Snapshot) -> Result<Self> { if crate::is_mutant(4) {
    // the changed body
} else {
    // the original one
} }
```

A mutation that is not within the body of one function has a build of its own (one of them does), and so has a
mutant that does not compile with the others. A mutant can loop forever, so each has two minutes; one that is ended
then is not caught, whatever its test had printed. The stack frame of a function has room for all of its bodies. So
the tests of deep nesting, which make do with a stack of 1 MiB otherwise, have 16 MiB there
(`CHRONOGRAPH_TEST_STACK_KIB`).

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
| the dense phase drops the propagation pending at the switch | `dense_switch_continues_the_pending_propagation` |
| the dense switch counts distinct labels instead of writes | `dense_switch_counts_repeated_writes` |
| a densified update forgets invalidated labels restored unchanged | `densified_update_counts_labels_restored_unchanged` |
| dynamic connectivity trusts every removal (no reconnection search) | `dynamic_connectivity_detects_a_disconnecting_removal` |
| a difference of components reads the larger one of two components that share a renamed node | `tests::differences_after_one_edge_read_little_of_indexes_of_a_large_graph` (core unit) |
| a search around a removed edge starts at its first end, however long its list is | `a_removal_costs_the_same_whatever_other_branches_interned` |
| merge drops edges left dangling by a removed node | `merge_detects_edges_left_dangling_by_a_removed_node` |
| merge treats changes already present as conflicts | `merge_accepts_changes_already_present` |
| cycle-closing insertion never merges strong components | `strong_components_merge_on_cycle_closing_insertions` |
| removal inside a strong component trusted without a bypass | `strong_components_split_when_a_cycle_is_cut` |
| triangle insertions see edges of the same batch not processed yet | `triangle_formed_in_one_commit_counts_once` |
| core insertion never evicts a candidate that loses support | `core_insertion_evicts_unsupported_candidates` |
| flow above a lowered capacity is kept (no repair) | `flow_repairs_flow_above_a_lowered_capacity` |
| Dinic stops after one phase | `max_flow_uses_augmenting_paths_of_every_length` |
| spanning forest ties ordered by the larger endpoint ID first | `spanning_forest_ties_follow_the_id_order` |
| the cut rule reconnects with the first crossing edge it reads, not the lightest | `spanning_forest_cut_takes_the_lightest_crossing_edge` |
| a dominator insertion skips the affected nodes one level deeper than the common ancestor's children | `dominator_insertion_moves_nodes_two_levels_below_the_common_ancestor` |
| content digest ignores weights | `content_digest_covers_weights` |
| change-set composition skips the boundary check | `composition_rejects_mismatched_boundaries` |
| content digest ignores attributes | `content_digest_covers_attributes` |
| rebuilding an ancestor skips restoring node attributes | `ancestors_restore_attributes` |
| commit timestamps may decrease | `timestamps_cannot_decrease` |
| an undirected edge's cost attribute applies in one direction only | `undirected_costs_apply_in_both_directions` |
| one fractional cost makes Dijkstra compare rounded sums of large whole numbers | `dijkstra_adds_large_integers_exactly_beside_fractions` (`tests/real_weights.rs`) |
| the size check of a graph product ignores what self-loops add | `algorithms::operators::tests::sizes_are_known_in_advance` (core unit) |
| contacts of one instant are scanned once (no same-instant chains) | `instantaneous_contacts_chain_at_one_instant` |
| a ref update ignores the expected commit (no compare-and-swap) | `ref_updates_compare_and_swap` |
| a serializable update compares with a re-read tip (lost update) | `update_reruns_after_a_concurrent_write` |
| a multigraph projects the most expensive parallel edge | `projection_is_the_cheapest_parallel_edge` |
| a batch of cheaper parallel edges leaves the projected weight as it was | `projection_is_the_cheapest_parallel_edge` |
| an inferred or integrated triple gives its weight to a pair that has a cheaper edge | `ontology::tests::what_is_written_keeps_the_smallest_weight_of_a_pair` (core unit) |
| a version built in one pass takes the order of its IDs for that of their handles | `tests::a_version_filled_in_one_pass_is_the_one_that_edits_make` (core unit) |
| multigraph change sets are applied to the projected edges directly | `multigraph_merges_recompute_the_projection` |
| a query binds the same edge twice in one MATCH | `query_relationships_are_used_once` |
| variable-length patterns stop at their minimum length | `query_variable_length_reaches_the_maximum` |
| SET applies conflicting values for one property (the last one wins) | `execute_set_conflicts_are_errors` |
| DELETE removes a node that keeps relationships without DETACH | `execute_delete_needs_detach_for_connected_nodes` |
| copying a relationship writes its attribute `weight` to the edge weight | `execute_relationship_copies_keep_the_weight` |
| MERGE matches only the nodes that existed before the clause | `execute_merge_sees_the_rows_before` |
| the iterations of `FOREACH` keep the elements that an earlier one deleted | `execute_foreach_iterations_forget_deleted_nodes` |
| a deleted relationship is mistaken for the one created after it between the same nodes | `execute_recreated_relationships_are_other_ones` |
| MERGE looks for the weight that it creates among the attributes | `execute_merge_matches_the_edge_weight` |
| MERGE creates an element with a NaN or a nested null, which it never finds again | `merge_creates_only_what_it_finds_again` (`tests/query_updates.rs`) |
| MERGE asks for the degree of a node, which its own creation changes | `merge_asks_for_nothing_that_it_changes` (`tests/query_updates.rs`) |
| DELETE refuses a part of a list for what the rest of the list holds | `delete_refuses_by_form_only_what_a_row_refuses` (`tests/query_updates.rs`) |
| a failing statement applies the changes made before the error | `execute_errors_leave_the_workspace_unchanged` |
| a lookup keeps a statement from the nodes on which an earlier condition raises an error | `query::seek::tests::a_lookup_does_not_hide_the_errors_of_other_nodes` (core unit) |
| with max_rows, a pattern is searched backwards over trails, and those that this leaves out do not count | `query::seek::tests::a_row_limit_counts_the_same_whatever_is_looked_up` (core unit) |
| a subquery fails for a variable that is no node, and a check behind it comes first all the same | `errors_in_subqueries_stay_where_they_are` (`tests/standing_queries.rs`) |
| a subquery cannot fail even if a limit counts its rows, and is asked before a condition that nothing meets | `query::seek::tests::a_condition_that_can_fail_waits_for_those_before_it` (core unit) |
| a comprehension cannot fail although its list can | `query::seek::tests::a_condition_that_can_fail_waits_for_those_before_it` (core unit) |
| a subquery does not know what the variables are that it takes from outside, and tries every node | `a_subquery_is_searched_from_its_variables_from_outside` (`tests/standing_queries.rs`) |
| an update does not follow a change through the list of a comprehension if another subquery has its element | `a_change_leads_back_through_the_lists_that_it_is_in` (`tests/standing_queries.rs`) |
| a change in a subquery within another one does not lead out of it | `a_change_leads_out_of_subqueries_in_subqueries` (`tests/standing_queries.rs`) |
| a subquery is asked again because of what only the rest of the query reads | `what_only_the_outer_part_reads_asks_no_subquery_again` (`tests/standing_queries.rs`) |
| an answer within one that has stayed the same is kept as it was on the version before | `an_answer_within_one_that_stays_the_same_is_kept_as_it_is_now` (`tests/standing_queries.rs`) |
| an update that has no work left takes a value for one that fails | `an_update_gives_up_within_the_subqueries_of_an_aggregate` (`tests/standing_queries.rs`) |
| a clause that writes reads the answers of subqueries from before it | `subqueries_count_what_was_written_before` (`tests/query_updates.rs`) |
| an update forgets that rows have asked a subquery whose answer is the same for all | `a_subquery_without_outer_variables_is_asked_once` (`tests/standing_queries.rs`) |
| a lookup takes a list with a node in it for a value that nothing is ordered with | `query::seek::tests::ranges_of_lists_leave_none_out` (core unit) |
| IN goes through its list for every row | `query::seek::tests::lists_are_gone_through_once` (core unit) |
| the lookup indexes of a workspace miss its writes | `lookup::tests::indexes_follow_every_history` (core unit) |
| a version takes over the lookup index of an ancestor without the changes since | `lookup::tests::indexes_follow_every_history` (core unit) |
| the lookup index kept for a version has the uncommitted changes of a workspace | `lookup::tests::indexes_follow_every_history` (core unit) |
| the parent of a refused version goes on with an index that knows the refused IDs | `lookup::tests::the_parent_of_a_refused_version_has_none_of_its_indexes` (core unit) |
| a page waits for an index of the types of all relationships | `query::seek::tests::a_page_gets_an_index_of_types_only_if_it_is_not_full_soon` (core unit) |
| generated node IDs do not skip the IDs in use | `execute_generated_ids_skip_taken_ones` |
| an aggregate in `ORDER BY` reads the column that hides its variable | `query_columns_do_not_hide_variables_from_aggregates` |
| a statement may nest deeper than the stack is sure to hold | `query_nesting_is_limited` |
| a value that another clause gave counts as a node as soon as a pattern uses its variable | `the_statement_says_which_columns_hold_nodes_or_relationships` (`tests/query.rs`) |
| the PageRank index gives an added node no residual (teleport and dangling share) | `pagerank_index_tracks_node_additions` |
| a local index looks one hop less around every change | `local_index_recomputes_the_whole_radius` |
| the WebAssembly protocol accepts integral floats as weights | `tests::weights_stay_exact_unsigned_integers` (wasm) |
| the WebAssembly protocol does not escape tag-like attribute maps | `tests::attribute_values_and_query_parameters_round_trip` (wasm) |
| the WebAssembly protocol takes a tagged number for an object with that key | `tests::numbers_are_no_dictionaries` (wasm) |
| a WebAssembly commit keeps the edits before a failing one | `tests::edits_apply_all_or_nothing` (wasm) |
| WebAssembly Datalog facts lose the type of integral floats | `datalog::tests::facts_keep_the_type_of_their_numbers` (wasm) |
| WebAssembly rows and feeds of standing queries lose the type of integral floats | `standing::tests::rows_and_feeds_keep_the_type_of_their_numbers` (wasm) |
| a rejected WebAssembly request keeps the node IDs and version numbers that it used | `tests::rejected_requests_leave_no_trace` (wasm) |
| a repository stores a received object whose parent it lacks (history gap) | `malformed_and_hostile_requests_are_rejected` (remote) |
| a repository server accepts any token | `tokens_are_enforced` (remote) |
| a token that allows reading only can write | `read_tokens_read_and_cannot_write` (remote) |
| a push that loses a race reports a ref conflict instead of re-checking | `racing_pushes_fail_as_not_fast_forward` (remote) |
| replication trusts the history a remote lists | `a_dishonest_history_listing_is_detected` (remote) |
| a client accepts a history listing that names a commit twice | `listings_that_lead_in_circles_are_detected` (remote) |
| every read of an answer gets the whole waiting time (a server that trickles holds its client) | `servers_that_stall_are_given_up` (remote) |
| the host of a remote URL may hold any character (header injection) | `remote::tests::urls_parse_strictly` (core unit) |
| a publish that loses a race compares versions, not commits (removed content comes back) | `a_stale_publish_never_replays_what_its_base_holds` (repository) |
| a publish creates a ref again that was deleted meanwhile | `repo::publish::tests::a_publish_that_loses_races_adds_its_own_commits_only` (core unit) |
| a ref is created beside one whose name differs only in letter case | `names_that_differ_only_in_case_never_share_a_ref` (repository) |
| a ref is not created if another writer removes one of its directories meanwhile | `repo::refs::tests::a_ref_is_created_whoever_removes_its_directories` (core unit) |
| two writers remove and create the directories of a new ref as fast as they can until one gives up | `repo::refs::tests::two_writers_do_not_keep_each_other_busy_with_directories` (core unit) |
| two writers create refs whose names differ only in letter case at the same moment | `repo::refs::tests::a_ref_is_not_created_beside_one_that_is_being_created` (core unit) |
| a ref does not wait for the lock of a ref above it | `refs_beside_everything_that_there_can_be_of_another` (repository) |
| the lock of a ref below a new one counts as a ref | `a_new_ref_is_refused_for_the_strongest_reason` (repository) |
| a look at a ref counts although another file has taken its place | `repo::refs::tests::a_look_at_a_ref_finds_what_it_held_at_some_moment` (core unit) |
| a clone moves refs before it has checked all of them | `a_clone_into_an_existing_repository_moves_all_refs_or_none` (repository) |
| a garbage collection does not wait for writers that have begun (an object loses its history) | `repo::gc::tests::an_object_is_never_stored_without_its_history_during_a_collection` (core unit) |
| a garbage collection does not look at the refs again (a ref loses its commit) | `repo::gc::tests::a_ref_can_be_pointed_at_an_unreachable_commit_during_a_collection` (core unit) |
| a garbage collection looks for packs again when it chooses, and deletes one that has come since it began | `repo::gc::tests::a_pack_that_comes_during_a_collection_stays_with_its_history` (core unit) |
| the packs are listed again for every commit of a history in the trash | `repo::gc::tests::a_long_history_comes_back_from_the_trash_at_once` (core unit) |
| commits come back from the trash in a pack although what they link to is about to be deleted | `repo::gc::tests::a_commit_is_never_taken_from_the_trash_without_its_history` (core unit) |
| a garbage collection writes all packs anew before it deletes the first | `repo::gc::tests::space_is_freed_before_it_is_needed` (core unit) |
| a look for many commits lists the packs again for each that is missing | `repo::objects::tests::commits_that_are_missing_cost_no_lists_of_the_packs` (core unit) |
| a garbage collection does not check the commits that stay | `garbage_collection_deletes_nothing_when_something_that_stays_is_damaged` (repository) |
| a stored merge does not name the version it merged (nobody can revert that after a reload) | `what_a_merge_brought_in_can_be_reverted_after_a_reload` (repository) |
| a repository stores a merge without the version it merged | `repo::object::tests::malformed_merges_are_rejected` (core unit) |
| a garbage collection deletes what was merged | `merges_match_a_model_of_histories` (repository) |
| a ref cannot move to a merge that has its commit on the merged side | `a_ref_can_move_to_a_merge_of_its_commit` (repository) |
| a history asks for the name of a node that a transaction has taken back (it panics) | `tests::a_history_does_not_need_the_name_of_what_a_transaction_has_taken_back` (core unit) |
| a load that is stopped leaves its IDs to the branches beside it | `cancel::tests::parallel_edges_and_triples_change_as_a_whole_or_not_at_all` (core unit) |
| a load that is stopped leaves its IDs in a new graph | `cancel::tests::parallel_edges_and_triples_change_as_a_whole_or_not_at_all` (core unit) |
| a batch of attributes asks for a name again to report an error (it can be another one by then) | `a_batch_asks_every_name_once_also_for_an_error` (attributes) |
| a publish replaces the published history by another one if nobody else has moved the ref | `a_publish_never_replaces_another_history` (repository) |
| a garbage collection does not see what is left of an interrupted creation of the repository | `repo::gc::tests::what_is_left_of_an_interrupted_creation_is_deleted` (core unit) |
| a publish replays what the tip has merged (removed content comes back) | `a_publish_never_replays_what_the_tip_has_merged` (repository) |
| a handle remembers a merge although it loads another version of what was merged | `versions_with_equal_commits_load_as_one` (repository) |
| a load begins again whenever its handle forgets versions (it need not end) | `repo::objects::tests::a_load_ends_whatever_its_handle_remembers_meanwhile` (core unit) |
| a server lists merged versions to clients that do not know them | `listings_name_merged_versions_to_clients_that_know_them` (remote) |
| a server remembers the graphs that its check has refused | `remote::tests::a_server_forgets_what_its_checks_have_loaded` (core unit) |
| a server remembers the graphs of all refs that were ever pushed | `remote::tests::a_server_forgets_what_its_checks_have_loaded` (core unit) |
| a server loads again what a ref holds that was just checked | `remote::tests::a_server_forgets_what_its_checks_have_loaded` (core unit) |
| a certificate repair takes any predecessor as the new parent (no level check) | `strong_component_certificates_need_a_lower_parent` |
| an inserted arc between components is left out of their boundary lists | `strong_component_boundary_lists_record_inserted_arcs` |
| a back arc moves its origin's component without checking that no arc enters it | `only_sources_and_sinks_move_without_a_search` |
| a back arc moves its target's component without checking that no arc leaves it | `only_sources_and_sinks_move_without_a_search` |
| a certificate repair reads the whole list of a hub | `repairs_at_many_hubs_leave_the_budget_alone` (`tests/strong_components.rs`) |
| strong components are searched from the nodes in the order of their handles | `tests::indexes_do_the_same_work_whatever_discarded_branches_interned` (core unit) |
| indexes process changes in the order of their handles | `tests::indexes_do_the_same_work_whatever_discarded_branches_interned` (core unit) |
| a work budget grows with the handles that discarded branches took | `tests::indexes_do_the_same_work_whatever_discarded_branches_interned` (core unit) |
| a zero flow continued as an incremental update once the sink is reachable | `a_zero_flow_reaching_the_sink_reports_a_rebuild` |
| merging an undersized last block into its neighbour drops the neighbour's entries | `adjacency::tests::every_operation_matches_a_sorted_model` (core unit) |
| an edit of a chunked bucket copies every block it does not touch | `tests::an_edit_at_a_hub_copies_one_block_and_shares_the_rest` (core unit) |
| the exact simplex never switches to Bland's rule (cycles on degenerate pivots) | `lp_beale_example_terminates` |
| a basis found in floating point counts as optimal whatever its exact reduced costs are | `lp_exact_reduced_costs_refute_a_misleading_float_basis` |
| a solution lifted from its residues is taken before it is long enough to be certain | `lp::lift::tests::solutions_match_the_rational_factorization` (core unit) |
| an infeasible program reports the duals of its last basis as Farkas multipliers | `lp_infeasible_programs_return_verified_farkas_multipliers` |
| column generation prices paths without the master problem's edge prices | `multicommodity_pricing_uses_the_edge_prices` |
| random regular graphs come straight from the pairing (some are likelier than others) | `algorithms::generators::tests::regular_graphs_are_equally_likely` (core unit) |
| color refinement never splits by the parts of a class that was split | `algorithms::isomorphism::tests::refinement_matches_recoloring_in_rounds` (core unit) |
| an isomorphism search keeps skipping the host nodes that a taken-back choice frees | `algorithms::isomorphism::tests::leaves_are_matched_in_every_order` (core unit) |
| numeric assortativity rounds the values before it subtracts them | `algorithms::stats::tests::numeric_assortativity_does_not_depend_on_a_common_offset` (core unit) |
| long division never adds the divisor back after an overestimated quotient digit | `bigint::tests::long_division_adds_back` (core unit) |
| Datalog deletion never rederives facts that still have another derivation | `datalog_deletion_rederives_facts_with_another_derivation` |
| Datalog deletion keeps a fact supported by premises of its own rank | `datalog_facts_that_only_support_each_other_are_deleted` |
| Datalog deletion does not recheck the facts derived through a deleted fact | `datalog_deletions_reach_facts_derived_through_deleted_ones` |
| Datalog counting reads every other literal in the new version (joint changes counted twice) | `datalog_counting_counts_a_derivation_gained_twice_once` |
| a Datalog update undoes a recursive relation until that has cost as much as a full evaluation | `an_update_that_undoes_most_of_a_result_gives_up_early` (`tests/datalog.rs`) |
| a Datalog update judges a wave of deletions by the first facts in it | `facts_with_many_derivations_are_worth_checking` (`tests/datalog.rs`) |
| a Datalog update takes the derivations that a join gains for losses | `an_update_gives_up_on_a_join_that_loses_most_derivations_not_on_one_that_gains_them` (`tests/datalog.rs`) |
| a Datalog update reads a relation for every change that joins with nothing, without end | `an_update_stops_when_it_reads_a_relation_for_every_change_in_vain` (`tests/datalog.rs`) |
| a Datalog update looks at its bounds only now and then, after a million units of work | `one_changed_fact_takes_an_update_no_further_than_an_evaluation` (`tests/datalog.rs`) |
| a Datalog update undoes all that one changed fact took part in before it weighs that | `one_changed_fact_that_takes_most_away_is_not_followed_to_the_end` (`tests/datalog.rs`) |
| Datalog ignores changes of negated relations | `datalog_negation_follows_the_negated_relation` |
| Datalog looks for an aggregate's lost matches in the new version | `datalog_aggregate_groups_follow_lost_matches` |
| a Datalog `sum` whose additions left 128 bits on the way and came back loses its total | `sums_are_exact_in_every_order` (`tests/datalog.rs`) |
| a negated Datalog string test holds for arguments that are not strings | `string_tests_and_their_negations_need_two_strings` (`tests/datalog.rs`) |
| the Datalog parser does not count signs as levels of nesting (the stack overflows) | `deep_nesting_is_refused_whatever_its_form` (`tests/datalog.rs`) |
| the conservative Datalog policy maintains deletions without reporting a rebuild | `datalog_conservative_policy_rebuilds_after_a_deletion` |
| the conservative Datalog policy takes a label for deleted that the other label attribute still provides | `conservative_rebuilds_follow_the_facts_that_commits_delete` (`tests/datalog.rs`) |
| a Datalog build numbers the values of an undirected edge at its smaller handle | `tests::declarative_indexes_do_the_same_work_whatever_discarded_branches_interned` (core unit) |
| Datalog results cached by version depth (shared sibling state) | `datalog_sibling_results_are_independent` |
| Datalog explanations accept premises of any rank (a fact can justify itself) | `datalog_explanations_never_justify_a_fact_by_itself` |
| Datalog explanations list a premise that several steps share before one of them | `explanations_list_shared_premises_after_every_use` (`tests/datalog.rs`) |
| a Datalog index keeps the values that no fact of its version holds (memory of an endless stream grows) | `replaced_values_are_freed_with_the_versions_that_held_them` (`tests/datalog.rs`) |
| Datalog change feeds take the numbers of values in two versions for the values | `datalog::tests::the_dictionary_holds_the_values_of_the_facts` (core unit) |
| RDFC-1.0 keeps the first permutation of a group instead of the one with the smallest path | `rdf::tests::canonical_forms_do_not_depend_on_blank_node_labels` (core unit) |
| RDFC-1.0 lets the permutations of a group share one issuer | `rdf::tests::canonical_forms_do_not_depend_on_blank_node_labels` (core unit) |
| the RDFC-1.0 work limit is never enforced | `rdf::tests::the_work_limit_stops_canonicalization` (core unit) |
| isomorphic blank node components get the same stable labels (and merge) | `rdf::tests::isomorphic_blank_node_components_stay_apart` (core unit) |
| an annotation property with two values is folded into one attribute (a value is lost) | `rdf::tests::annotations_that_would_lose_values_stay_triples` (core unit) |
| an attribute with the key `rdf:reifies` is written, and read back as triples | `rdf::tests::attributes_that_would_not_fold_back_are_rejected` (core unit) |
| the reifier of an annotation gets the label of a blank node inside a triple term | `rdf::tests::reifier_labels_avoid_blank_nodes_inside_triple_terms` (core unit) |
| a re-import keeps the triples a release dropped between nodes that stay | `rdf::tests::reimports_remove_dropped_triples_between_kept_nodes` (core unit) |
| an appended document shares the blank nodes of the workspace that have its labels | `rdf::tests::appended_blank_nodes_are_new_ones` (core unit) |
| carriage returns in literals are written unescaped | `rdf::tests::control_characters_round_trip_through_every_format` (core unit) |
| language tags keep the case they were written in (one literal, two nodes) | `rdf::tests::language_tags_are_case_insensitive` (core unit) |
| relative references resolve `/../` without removing a segment | `rdf::iri::tests::rfc3986_reference_resolution_examples` (core unit) |
| a time without a time zone is compared as if it were UTC | `rdf::xsd::tests::dates_and_times_follow_the_partial_order` (core unit) |
| the Turtle writer nests brackets and triple terms deeper together than the parser reads | `rdf::tests::documents_at_the_nesting_limit_can_be_read_back` (core unit) |
| a blank node without a label takes one that the document uses further on | `rdf::tests::generated_labels_leave_out_those_of_the_document` (core unit) |
| a standing query looks for the matches an update loses in the target version | `standing_lost_matches_are_found_on_the_previous_version` |
| a standing query seeds delta queries at changed nodes only (changed edges seed nothing) | `standing_new_edges_between_existing_nodes_seed_matches` |
| a standing query's prefixes may bind changed edges (a match with two changed edges counts twice) | `standing_a_triangle_closed_by_two_new_edges_counts_once` |
| a standing query's edge seeds may start at a changed node (a new node and its edge count twice) | `standing_a_new_node_and_its_edges_count_once` |
| a standing query seeds an undirected edge in one orientation only | `standing_undirected_edges_seed_both_orientations` |
| a standing query takes the end of an undirected edge that came first for its start | `the_relationships_of_an_undirected_graph_have_one_orientation` (`tests/standing_queries.rs`) |
| a match that an update of a standing query finds brings a trail of its own | `query::standing::tests::matches_of_an_update_share_the_trails_that_are_there` (core unit) |
| a new edge makes a standing query look at all edges of a hub that lacks the label | `a_new_relationship_at_a_hub_without_the_label_costs_little` (`tests/standing_queries.rs`) |
| a subquery behind a projection takes a name for what it was before | `attributes_are_read_of_the_kind_of_element_that_a_name_stands_for` (`tests/standing_queries.rs`) |
| clauses that a changed element is not connected to may bind other changed ones before it | `standing_unconnected_patterns_count_two_changes_once` |
| a standing query keeps the row of nulls of an `OPTIONAL MATCH` that gets a match | `standing_optional_matches_trade_places_with_their_row_of_nulls` |
| a standing query goes on from a row of nulls that only one version has | `standing_a_row_of_nulls_of_one_version_is_no_prefix_in_the_other` |
| a changed edge seeds variable-length relationships as their first hop only | `standing_trails_change_with_an_edge_in_their_middle` |
| a standing query overlooks a change of a node in the middle of a trail that it holds | `standing_held_trails_change_with_a_node_in_their_middle` |
| a stage of a standing query overlooks the rows that others push off the page before it | `standing_a_page_hands_on_the_rows_that_others_shift` |
| a row of a standing query stays in place when the row that it goes on from moves | `standing_rows_move_with_the_rows_they_go_on_from` |
| a standing query searches a row that an update touched for changed elements once more | `standing_a_touched_row_goes_on_once` |
| a standing query ignores attribute and label changes of nodes | `standing_label_changes_are_followed` |
| a standing query ignores the degree changes that `degree()` reads | `standing_degree_changes_reach_the_matches_that_read_them` |
| a standing query's `sum` adds the values of the members a group loses | `standing_sums_subtract_the_values_of_lost_members` |
| the conservative standing-query policy maintains removals without reporting a rebuild | `standing_conservative_policy_rebuilds_after_a_removal` |
| standing-query results cached by version depth (shared sibling state) | `standing_sibling_results_are_independent` |
| a standing query's change feed lists a row lost and found again unchanged as removed and added | `standing_change_feeds_cancel_rows_lost_and_regained` |
| only the first triple of a standing SPARQL pattern sees a change | `a_batch_can_change_both_sides_of_a_join` (`tests/standing_sparql.rs`) |
| a kept answer over a merge of graphs overlooks a graph with the label of a blank node | `a_graph_with_the_label_of_a_merged_blank_node_changes_that_label` (`tests/standing_sparql.rs`) |
| a standing SPARQL `OPTIONAL` counts pairs its filter rejects | `standing_sparql_optional_tracks_passing_matches_only` (`tests/standing_sparql.rs`) |
| a standing SPARQL `MINUS` removes solutions sharing no bound variable | `standing_sparql_minus_needs_a_shared_binding` (`tests/standing_sparql.rs`) |
| a standing SPARQL `EXISTS` forgets its reads after evaluation | `standing_sparql_exists_remembers_an_unsuccessful_scan` (`tests/standing_sparql.rs`) |
| a standing SPARQL page follows its end but not its beginning | `standing_sparql_pages_move_even_when_the_added_row_is_not_on_the_page` (`tests/standing_sparql.rs`) |
| a standing SPARQL query keeps the order of a superseded plan | `standing_sparql_replans_ties_and_order_sensitive_aggregates` (`tests/standing_sparql.rs`) |
| a standing SPARQL merge loses a triple when one graph loses it | `standing_sparql_union_of_from_graphs_counts_a_triple_once` (`tests/standing_sparql.rs`) |
| a standing SPARQL feed removes a duplicate only once | `standing_sparql_optional_tracks_passing_matches_only` (`tests/standing_sparql.rs`) |
| standing SPARQL ignores changes of annotations on existing edges | `standing_sparql_annotation_changes_do_not_lose_the_assertion` (`tests/standing_sparql.rs`) |
| a standing SPARQL update does not stop at its work budget | `standing_sparql_large_changes_record_an_abandoned_update` (`tests/standing_sparql.rs`) |
| a standing SPARQL update checks the budget only after a whole `EXISTS` | `the_budget_stops_a_single_large_exists_before_it_finishes` (`tests/standing_sparql.rs`) |
| a standing SPARQL query skips a named graph before evaluating its initial `VALUES` | `an_intermediate_limit_precedes_a_miss_in_a_named_graph` (`tests/standing_sparql.rs`) |
| a standing SPARQL `COUNT` of a variable includes unbound occurrences | `a_variable_count_skips_unbound_members_without_reading_the_group` (`tests/standing_sparql.rs`) |
| SHACL dependency search never seeds the reads of inverse steps | `shacl_inverse_steps_seed_the_dependency_search` |
| SHACL dependency search stops at references to nested shapes | `shacl_dependency_search_follows_nested_shapes` |
| SHACL ignores new objects of `sh:targetObjectsOf` predicates | `shacl_target_objects_of_follow_their_predicate` |
| SHACL ignores `rdfs:subClassOf` changes of the classes the shapes use | `shacl_subclass_changes_reach_class_targets` |
| the conservative SHACL policy maintains removals without reporting a rebuild | `shacl_conservative_policy_rebuilds_after_a_removal` |
| SHACL validations cached by version depth (shared sibling state) | `shacl_sibling_results_are_independent` |
| `sh:qualifiedValueShapesDisjoint` counts values that conform to a sibling shape | `shacl_qualified_disjoint_values_exclude_sibling_shapes` |
| a SPARQL text may nest deeper than the stack is sure to hold | `nesting_is_limited_to_128_levels` (`tests/sparql.rs`) |
| the first SPARQL query on a snapshot joins in another order than the next one | `the_order_of_solutions_does_not_depend_on_earlier_queries` (`tests/sparql.rs`) |
| graphs of `FROM` share their blank nodes (a union instead of the RDF merge) | `a_merge_does_not_share_blank_nodes` (`tests/sparql.rs`) |
| a subquery in `EXISTS` does not see the solution at hand | `exists_gives_its_solution_to_subqueries` (`tests/sparql.rs`) |
| a triple term at the end of a path stays a variable although `EXISTS` gives all of its parts a value | `exists_puts_its_values_into_triple_terms` (`tests/sparql.rs`) |
| a SPARQL query computes all solutions although `LIMIT`, `ASK` or `EXISTS` needs a part of them | `sparql::pipeline::tests::nothing_is_read_that_the_answer_does_not_need` (core unit) |
| a SPARQL query checks all parallel edges between two nodes before it gives the first | `what_comes_after_the_answer_can_be_anything` (`tests/sparql.rs`) |
| a SPARQL path between two given nodes reads every triple of the first one | `a_limit_reads_the_edges_that_its_answers_need` (`tests/sparql.rs`) |
| a SPARQL path gives a node again to which several ways lead | `a_limit_reads_the_edges_that_its_answers_need` (`tests/sparql.rs`) |
| a filter in a group inside an `OPTIONAL` sees the solutions before it | `a_filter_in_a_group_of_its_own_does_not_see_the_solutions_before_an_optional` (`tests/sparql.rs`) |
| `ORDER BY` puts equal values in the order of their texts before it asks the next condition | `equal_values_leave_the_order_to_the_next_condition` (`tests/sparql.rs`) |
| `MIN` and `GROUP_CONCAT` leave out what is unbound | `an_unbound_value_is_a_value_to_an_aggregate` (`tests/sparql.rs`) |
| a new blank node gets the label of one inside a triple term that is a parameter | `new_blank_nodes_are_none_of_those_in_parameters` (`tests/sparql.rs`) |
| the functions `RAND`, `STRUUID` and `BNODE` are called as solutions are asked for, not step by step | `the_order_of_solutions_is_the_one_of_evaluating_step_by_step` (`tests/sparql.rs`) |
| a SPARQL join compares every left solution with all right ones that share a variable with it | `sparql::pipeline::tests::joins_compare_only_solutions_that_can_agree` (core unit) |
| a SPARQL pattern finds a triple term inside another one only if a triple has it as its object | `patterns_match_triple_terms_like_a_search_through_all_triples` (`tests/sparql.rs`) |
| a triple term that a SPARQL query puts together misses the blank nodes that a merge has renamed | `from_equals_the_merge_written_out` (`tests/sparql.rs`) |
| a SPARQL update renames blank nodes with attributes (the attributes are lost) | `blank_nodes_with_more_than_rdf_keep_their_labels` (`tests/sparql.rs`) |
| a SPARQL update gives the triples around a new one the weight 1 | `blank_nodes_with_more_than_rdf_keep_their_labels` (`tests/sparql.rs`) |
| a SPARQL update removes a node with attributes together with its last triple | `an_update_changes_what_it_says_and_nothing_else` (`tests/sparql.rs`) |
| a SPARQL update leaves the weight between two nodes as it was before their triples changed | `an_update_changes_what_it_says_and_nothing_else` (`tests/sparql.rs`) |
| a SPARQL update leaves a gap in the numbers of equal blank node structures | `random_updates_equal_loading_the_resulting_dataset` (`tests/sparql.rs`) |
| a SPARQL update looks for the copies of a structure by the first blank node, which can be an annotation | `copies_are_counted_by_the_blank_nodes_that_are_there` (`tests/sparql.rs`) |
| a SPARQL update finds the blank nodes in triple terms and names of graphs of an older version | `sparql::places::tests::a_moved_index_equals_a_new_one` (core unit) |
| a SPARQL pattern takes an edge whose ends are no terms for a triple | `a_pattern_is_an_error_if_something_fits_that_is_no_triple` (`tests/sparql.rs`) |
| a SPARQL pattern leaves out attributes that are no annotation | `a_pattern_is_an_error_if_something_fits_that_is_no_triple` (`tests/sparql.rs`) |
| a literal as the predicate of a SPARQL pattern finds the edge that has its text as the key | `a_term_finds_the_same_triples_wherever_it_comes_from` (`tests/sparql.rs`) |
| `GRAPH ?g` in an `EXISTS` that gives `?g` a literal looks for a graph with that name | `a_term_finds_the_same_triples_wherever_it_comes_from` (`tests/sparql.rs`) |
| a union of graphs takes a key with an empty graph name for a triple of the default graph | `queries_find_the_triples_of_the_selected_graphs_by_their_keys` (`tests/shacl.rs`) |
| an updated SHACL validator accepts an edge that is no triple, on which a new one fails | `validations_and_reasoners_fail_on_the_versions_on_which_new_ones_fail` (`tests/shacl.rs`) |
| a moved reasoner accepts an edge that is no triple, on which a new one fails | `validations_and_reasoners_fail_on_the_versions_on_which_new_ones_fail` (`tests/shacl.rs`) |
| a check of a nested shape ends before a query that signals a failure | `a_nested_check_that_has_failed_goes_on_to_the_queries` (`tests/shacl.rs`) |
| the labels of blank nodes in the shapes graph decide which constraint comes first | `the_names_of_blank_nodes_in_shapes_decide_about_nothing` (`tests/shacl.rs`) |
| SHACL shapes that no target leads to are not checked | `unused_definitions_are_checked_but_change_no_validation` (`tests/shacl.rs`) |
| a blank node of the shapes graph equals the one of the data that has its label | `a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it` (`tests/shacl.rs`) |
| a query takes a parameter for the blank node of the data that has its label | `a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it` (`tests/shacl.rs`) |
| a query names a blank node of the shapes graph as a triple term of the data can name another one | `a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it` (`tests/shacl.rs`) |
| a SHACL validator goes on with the shared blank nodes of the version that it left | `validations_follow_the_blank_nodes_that_the_shapes_graph_shares_with_the_data` (`tests/shacl.rs`) |
| a validation report makes one node of a shape and a focus node with its label | `reports_keep_the_blank_nodes_of_the_shapes_graph_and_of_the_data_apart` (`tests/shacl.rs`) |
| a rebuilt SHACL validator reports every result as removed and inserted | `counters_report_only_the_results_that_changed` (`tests/shacl.rs`) |
| a validator of entailments ignores the triples that are not entailed any more | `validations_of_entailments_equal_those_of_materialized_snapshots` (`tests/shacl.rs`) |
| a validator of entailments takes a literal that has a class by entailment for a focus node | `validations_of_entailments_equal_those_of_materialized_snapshots` (`tests/shacl.rs`) |
| a validator of entailments looks at every node whose types change | `updates_of_entailed_validations_follow_the_changed_entailments` (`tests/shacl.rs`) |
| the values of a component's parameters are not checked against their declarations | `shapes_graphs_follow_the_syntax_rules_of_the_recommendation` (`tests/shacl.rs`) |
| a cycle of shapes through `sh:xone` counts as one without negation | `ill_formed_shapes_graphs_are_rejected` (`tests/shacl.rs`) |
| a recursive shape keeps what an assumption that turned out wrong has decided | `recursive_shapes_have_their_greatest_solution` (`tests/shacl.rs`) |
| a pattern of a query that nothing connects to the focus node is not read | `updates_validate_what_a_query_connects_to_a_change` (`tests/shacl.rs`) |
| a query's path of length zero does not read whether the node is in the graph | `updates_validate_what_a_query_connects_to_a_change` (`tests/shacl.rs`) |
| a sequence of steps that may be empty matches a constant that the graph does not have | `sparql::prebound::tests::paths_with_steps_that_may_be_empty_ask_whether_their_ends_are_in_the_graph` (core unit) |
| an update skips the focus nodes for which a query of a new validation would fail | `updates_fail_where_a_query_of_a_new_validation_does` (`tests/shacl.rs`) |
| a triple term near the limit of nesting is no reason to evaluate the queries again | `updates_fail_where_a_query_of_a_new_validation_does` (`tests/shacl.rs`) |
| `OPTIONAL` in a query relies on variables that only later patterns bind | `updates_find_the_dependencies_that_do_not_follow_a_path` (`tests/shacl.rs`) |
| `LIMIT` and `SAMPLE` in a query take solutions in the order in which the engine finds them | `updates_find_the_dependencies_that_do_not_follow_a_path` (`tests/shacl.rs`) |
| a query of a shape takes the first of two terms that are equal for `ORDER BY` as the engine finds them | `updates_find_the_dependencies_that_do_not_follow_a_path` (`tests/shacl.rs`) |
| a query over several graphs misses the triples of the default graph | `queries_read_selected_graphs_as_one_graph` (`tests/shacl.rs`) |
| a path of length zero does not lead from a given term that the graph does not have to itself | `sparql::prebound::tests::one_plan_for_all_nodes_gives_what_values_insertion_gives` (core unit) |
| regular expressions let `$` match before a final newline (Perl rather than XPath) | `regex::tests::multi_line_anchors_follow_xpath` (core unit) |
| case-insensitive character ranges miss the case variants of their characters | `regex::tests::case_insensitivity_follows_case_variants` (core unit) |
| regular expressions nest without a limit | `regex::tests::nesting_is_limited_and_needs_no_stack` (core unit) |
| a replacement keeps the matches that a better one voids | `regex::tests::replacing_in_one_pass_equals_a_search_after_every_match` (core unit) |
| a replacement keeps the groups of every match that a better one may void | `regex::tests::matches_that_wait_take_little_memory_and_time` (core unit) |
| the reasoner reads the triples of graphs that were not selected | `ontology::tests::named_graphs_are_not_reasoned_over` (core unit) |
| a triple is deleted from a union of graphs that still has it in another graph | `ontology::tests::a_triple_leaves_a_union_with_the_last_graph_that_has_it` (core unit) |
| list rules read lists that do not end in `rdf:nil` | `ontology::tests::rules_without_their_premises_derive_nothing` (core unit) |
| a class under one of two disjoint classes is reported unsatisfiable | `ontology::tests::class_level_rules_decide_subsumption_and_satisfiability` (core unit) |
| generalized triples with literal subjects are reported as RDF triples | `ontology::tests::what_is_left_out_of_the_datatype_rules_makes_no_difference` (core unit) |
| the types of literals are not derived where a triple about `rdf:type` reads them | `ontology::tests::triples_about_rdf_type_read_the_types_of_literals` (core unit) |
| a property chain through `owl:differentFrom` does not read which literals differ | `ontology::tests::axioms_about_different_from_read_the_pairs_of_literals` (core unit) |
| the zeros of a floating-point type are one value, as for SPARQL | `ontology::datatypes::tests::values_are_identical_not_equal` (core unit) |
| a reasoner moved to another version keeps the entailments of its source | `ontology::tests::incremental_reasoning_equals_fresh_reasoning_on_random_histories` (core unit) |
| Datalog deletion never rederives facts that still have another derivation, under the ontology rule sets | `ontology::tests::incremental_reasoning_equals_fresh_reasoning_on_random_histories` (core unit) |
| the greedy repair adds correspondences by increasing confidence | `ontology::tests::repair_removes_the_cheapest_conflicting_correspondence` (core unit) |
| the hitting-set bound adds up conflicts that share correspondences (prunes the optimum) | `ontology::tests::exact_repairs_are_minimal_against_brute_force` (core unit) |
| alignment ties go to the larger source IRI | `ontology::tests::alignment_breaks_ties_by_iri_and_is_deterministic` (core unit) |
| integration records the matcher as the provenance | `ontology::tests::integration_records_provenance_and_builds_a_taxonomy` (core unit) |
| integration drops the evidence of a correspondence whose SKOS triple another one has | `ontology::tests::correspondences_that_share_a_triple_keep_their_evidence` (core unit) |
| blank nodes of two ontologies with the same label become one node | `ontology::tests::unions_are_rdf_merges` (core unit) |
| a graph with a blank name is another one once the triple is gone that it had | `ontology::tests::versions_share_a_blank_node_wherever_it_is_now` (core unit) |
| `revert` undoes a merged-in commit against the merge base (its branch's earlier commits too) | `revert_undoes_a_merged_commit_against_its_own_parent` |
| a merge does not record the version it merged (merged-in commits cannot be reverted) | `revert_undoes_a_merged_commit_against_its_own_parent` |
| a merge starts from the common ancestor in the tree of parents (what was undone comes back) | `a_branch_merged_again_brings_only_what_is_new` (merge) |
| a merge of branches that merged each other takes one of its bases for all elements | `branches_that_merged_each_other_start_from_the_latest_change` (merge) |
| a merge that something else has made counts as one without changes of its own | `merge_base::tests::a_merge_made_in_another_way_keeps_its_content` (core unit) |
| an edge needs its ends although nodes are implied by their edges (a conflict about a term of RDF) | `nodes_follow_from_edges_and_attributes_in_every_function` (`tests/implied_nodes.rs`) |
| a term stays without a triple when each side has taken another one of the last two | `versions_of_rdf_are_merged_as_sets_of_triples` (`tests/implied_nodes.rs`) |
| a merge whose nodes follow from their edges is made again as if they did not | `a_merge_is_made_again_with_the_rule_that_made_it` (`tests/implied_nodes.rs`) |
| later merges do not know which nodes a merge has taken or kept by itself | `merge_base::tests::merges_that_imply_their_nodes_equal_their_definition` (core unit) |
| an index of any version moves to a history started from another one | `only_an_index_of_the_cut_version_moves_on` (`tests/without_history.rs`) |
| a diff composes the commits after a cut from any older version | `tests::a_version_without_history_shares_the_graph_and_releases_the_past` (core unit) |
| a new history keeps the old one alive (memory of an endless stream grows) | `tests::a_version_without_history_shares_the_graph_and_releases_the_past` (core unit) |
| `advance` moves the indexes to the last version only | `stream::tests::advance_equals_one_request_per_commit_and_index` (wasm) |
| a flow whose source side lost an arc keeps its old cut | `reductions_away_from_the_flow_keep_the_cut` (`tests/max_flow.rs`) |
| a flow cut completely and solved from zero is reported as incremental | `a_flow_that_is_cut_completely_is_solved_from_zero` (`tests/max_flow.rs`) |
| a failed transaction leaves the IDs it interned in the lineage | `tests::a_failed_update_request_takes_back_every_id_it_interned` (core unit) |
| the table of ID ranks keeps the place of an ID that was taken back | `symbols::tests::rank_tables_follow_handles_that_change_their_identifier` (core unit) |
| the table of ID ranks reaches beyond the handles in use | `symbols::tests::a_rank_table_ends_with_the_handles_in_use` (core unit) |
| a statement that was stopped leaves its changes in the workspace | `cancel::tests::an_edit_or_a_statement_happens_as_a_whole_or_not_at_all` (core unit) |
| a batch of edits can be stopped half way | `cancel::tests::an_edit_or_a_statement_happens_as_a_whole_or_not_at_all` (core unit) |
| a call reports the token around another call as its own | `calls_nest_and_each_returns_the_error_for_its_own_token` (`tests/cancel.rs`) |
| a client that waits for its server cannot be stopped | `remote::tests::a_cancelled_client_does_not_wait_for_its_server` (core unit) |
| a lock has its name before it says who holds it | `repo::files::tests::a_lock_is_not_visible_before_its_holder_is_written` (core unit, Linux) |
| a lock without its name lies among the refs | `repo::files::tests::a_lock_that_is_being_written_is_in_nobodys_way` (core unit, Linux) |
| an operation that is stopped while it lets go of a lock leaves the lock behind | `repo::gc::tests::a_cancelled_operation_leaves_no_lock` (core unit) |
| an edit begins although its token has been cancelled | `no_edit_begins_after_a_cancellation` (`tests/cancel.rs`) |
| a statement changes the graph before its result has been made | `what_a_change_is_made_for_can_still_prevent_it` (`tests/cancel.rs`) |
| a workspace has been committed although its version was not published | `what_a_change_is_made_for_can_still_prevent_it` (`tests/cancel.rs`) |
| a garbage collection that was stopped leaves commits without their histories | `repo::gc::tests::a_cancelled_collection_forgets_what_it_has_deleted` (core unit) |
| a handle loads what its garbage collection had deleted when it was stopped | `repo::gc::tests::a_cancelled_collection_forgets_what_it_has_deleted` (core unit) |
| a merge that a rule has settled counts as one without changes of its own (what lost comes back) | `later_merges_start_from_a_merge_that_a_rule_has_settled` (`tests/merge_rules.rs`) |
| a node that a rule keeps loses the edges that the removal took along | `the_side_that_wins_has_what_it_has_made` (`tests/merge_rules.rs`) |
| a node that a rule brings back has only the edges that the change names | `the_side_that_wins_has_what_it_has_made` (`tests/merge_rules.rs`) |
| an edge that comes without a conflict is lost with one of its attributes | `crossed_merges_give_the_same_in_both_directions` (`tests/merge_rules.rs`) |
| an edge that stays with its node loses what the merge base had of it | `crossed_merges_give_the_same_in_both_directions` (`tests/merge_rules.rs`) |
| a change set that loses a triple leaves its annotations | `a_change_set_wins_or_loses_a_triple_as_a_whole` (`tests/merge_rules.rs`) |
| an answer about an edge is overruled by what a merge that is made again had made of it | `an_answer_about_an_edge_stands_where_its_end_comes_back_with_it` (`tests/merge_rules.rs`) |
| an answer brings back what the new base of a merge that is made again has taken away | `what_a_node_has_lost_does_not_come_back_with_an_answer` (`tests/merge_rules.rs`) |
| a merge that is made again asks about its conflicts once more | `a_merge_is_made_again_with_what_it_has_decided` (`tests/merge_rules.rs`) |
| an edge that the caller takes away stays for an older decision about its attributes | `what_the_caller_takes_away_does_not_stay_for_an_older_decision` (`tests/merge_rules.rs`) |
| what a merge has decided counts for a conflict with other values | `an_answer_counts_more_than_an_older_decision` (`tests/merge_rules.rs`) |
| what a merge has decided about a node counts for other edges there | `another_use_of_a_node_is_another_conflict` (`tests/merge_rules.rs`) |
| what a merge has decided does not count for the commits before it | `a_merge_is_made_again_with_what_it_has_decided` (`tests/merge_rules.rs`) |
| a merge before another one takes the value that it has rejected itself | `a_merge_goes_on_with_its_own_value_until_a_later_one_decides` (`tests/merge_rules.rs`) |
| what a merge has decided counts for the commits before it although it had no conflict there | `a_decision_is_only_about_what_was_in_conflict` (`tests/merge_rules.rs`) |
| a decision about one node counts for another one that a commit before the merge needs | `a_decision_is_only_about_what_was_in_conflict` (`tests/merge_rules.rs`) |
| a merge that keeps a node without edges is taken for one where nodes follow from their edges | `a_merge_keeps_what_its_two_versions_do_not_give_any_more` (`tests/merge_rules.rs`) |
| what the caller has decided against comes with a change of the merge itself | `what_the_caller_has_refused_does_not_come_with_something_else` (`tests/merge_rules.rs`) |
| a merge that is made again brings back what others have taken back | `a_merge_is_made_again_with_what_it_has_decided` (`tests/merge_rules.rs`) |
| a merge that is made again overrules what the new base has made of its own side | `a_merge_made_again_equals_its_definition` (`tests/merge_rules.rs`) |
| a merge that is made again takes the edges of a node away that its other side has again | `a_merge_is_made_again_with_what_it_has_decided` (`tests/merge_rules.rs`) |
| a value that a merge took away comes back with a node that others have made again | `a_value_stays_away_whatever_has_become_of_its_node` (`tests/merge_rules.rs`) |
| a node comes back with a merge that is made again although nothing speaks for it any more | `a_decision_about_a_node_needs_no_conflict` (`tests/merge_rules.rs`) |
| an older decision about a node counts more than the answer to a question about the same edges | `an_answer_counts_more_than_an_older_decision` (`tests/merge_rules.rs`) |
| an edge that a merge has kept is lost if the new base has changed it before | `a_merge_keeps_what_its_two_versions_do_not_give_any_more` (`tests/merge_rules.rs`) |
| what a merge has brought back is lost without a question where others have something else | `what_a_merge_has_brought_back_is_in_question_with_another_value` (`tests/merge_rules.rs`) |
| a node that an answer has kept loses what the merge has decided about its attributes | `a_node_comes_back_as_the_other_side_has_it_now` (`tests/merge_rules.rs`) |
| a merge that is made again takes an edge away with something new and does not ask | `an_edge_that_a_merge_has_removed_goes_as_it_was` (`tests/merge_rules.rs`) |
| a merge that is made again forgets the values that neither side had | `a_settled_merge_does_not_bring_back_what_was_taken_back` (`tests/merge_rules.rs`) |
| a rebase rebuilds every version from the newest one | `merge_base::tests::a_rebase_rebuilds_versions_from_near_ones` (core unit) |
| a merge that is made again takes away what it had left alone | `what_a_merge_has_left_alone_stays` (`tests/merge_rules.rs`) |
| a merge that is made again takes a triple of parts from both sides for one thing | `merge_base::tests::a_triple_put_together_is_made_again_part_by_part` (core unit) |
| the edges of an annotation are decided apart from its triple | `another_annotation_of_a_triple_is_another_conflict` (`tests/merge_rules.rs`) |
| a merge that has decided about a triple counts as one without a decision after a load | `a_merge_about_a_triple_counts_the_same_after_a_load` (`tests/merge_rules.rs`) |
| a settled merge does not know that it is one without a conflict by the other rule for nodes | `merge_base::tests::a_settled_merge_is_known_as_the_one_that_the_other_rule_makes` (core unit) |
| a merge by the other rule for nodes is made again as if somebody had decided about them | `a_merge_is_made_again_by_its_own_rule` (`tests/merge_rules.rs`) |
| a merge that a rebase makes again takes copies of what the other side knows for its news | `copies_of_commits_that_the_other_side_knows_are_no_news` (`tests/rewrite.rs`) |
| a merge that is made again decides about a triple whose annotations have changed | `another_annotation_of_a_triple_is_another_conflict` (`tests/merge_rules.rs`) |
| an edge that a crossed merge brings back has only a part of its attributes | `what_a_crossed_merge_brings_back_is_whole` (`tests/merge_rules.rs`) |
| the order of the parameters makes another query | `changes_compare_the_parameters_and_not_their_order` (`tests/standing_sparql.rs`) |
| a change set brings back an edge whose weight it does not know | `a_change_set_brings_back_what_it_knows` (`tests/merge_rules.rs`) |
| a node that a parallel edge keeps in use is a missing end as well | `the_side_that_wins_has_what_it_has_made` (`tests/merge_rules.rs`) |
| a ref moves to what a replay has made, and no check has seen it | `a_check_sees_every_version_that_a_ref_gets` (`tests/merge_rules.rs`) |
| the first of two equal rows is the one that goes from a history | `a_history_has_the_rows_of_every_version` (`tests/query_history.rs`) |
| the history of a query begins before the version that it shall begin with | `a_history_has_the_rows_of_every_version` (`tests/query_history.rs`) |
| the arrays of the arcs into the nodes have the costs of those out of them | `every_entry_of_the_adjacency_has_the_cost_of_its_arc` (`tests/real_weights.rs`) |
| an edge whose removal is in conflict takes its nodes with it | `conflicts_do_not_count_for_the_nodes_that_come_and_go` (`tests/implied_nodes.rs`) |
| a deleted annotation comes back if the other side has added a second one | `annotations_are_merged_one_by_one_in_every_function` (`tests/implied_nodes.rs`) |
| the edge of a triple starts from a version that both sides have merged (a conflict without a reason) | `both_sides_of_crossed_merges_start_from_what_they_have_merged` (`tests/implied_nodes.rs`) |
| a node in a list is lost if the statement about the list cannot be said in RDF (JSON-LD) | `nodes_and_graphs_are_kept_whatever_they_stand_in` (jsonld) |
| a carriage return that an entity stands for becomes a line feed (RDF/XML) | `rdf::tests::line_ends_are_normalized_in_the_document_and_not_in_entities` (core unit) |
| JSON-LD writes a 21-digit integer as a double | `decimal_tokens_become_integers_until_the_exact_boundary` (`tests/jsonld.rs`) |
| JSON-LD sorts JSON literal keys by Unicode scalar instead of UTF-16 | `json_literals_use_utf16_order_and_ecmascript_numbers` (`tests/jsonld.rs`) |
| JSON-LD assigns an anonymous node a label that occurs later | `generated_labels_do_not_capture_later_references` (`tests/jsonld.rs`) |
| JSON-LD reverses a twice-reversed property | `reverse_and_double_reverse_stay_in_the_named_graph` (`tests/jsonld.rs`) |
| JSON-LD folds a list with a shared cell | `the_writer_keeps_shared_cells_and_self_references_explicit` (`tests/jsonld.rs`) |
| RDF/XML entity expansion ignores the document budget (quadratic blowup) | `rdf::tests::entity_expansion_stops_billion_laughs_and_quadratic_blowup` (core unit) |
| duplicate `rdf:ID` values under the same base are accepted | `rdf::tests::rdf_id_uniqueness_is_checked_per_resolved_base` (core unit) |
| an anonymous blank node in RDF/XML takes a label used by `rdf:nodeID` further on | `rdf::tests::rdfxml_generated_labels_avoid_document_and_entity_node_ids` (core unit) |
| carriage returns in RDF/XML text are written unescaped (normalized to line feeds) | `rdf::tests::rdfxml_preserves_whitespace_and_canonical_xml_literals` (core unit) |
| `its:dir` sets a base direction in RDF/XML without `rdf:version="1.2"` | `rdf::tests::rdf12_xml_constructs_follow_version_scoping` (core unit) |
| a whole number and a float compare as rounded floats | `algorithms::ordered::tests::whole_numbers_and_floats_compare_by_their_exact_values` (core unit) |
| of several nodes at one distance the last one found comes first | `algorithms::ordered::tests::among_equal_distances_the_first_one_found_counts` (core unit) |
| a shorter way to a node whose distance is known goes unnoticed | `algorithms::ordered::tests::a_shorter_way_to_a_known_node_is_an_error` (core unit) |
| of two simple paths that cost the same after rounding, the one that was found later comes first | `algorithms::ordered::tests::searches_from_both_ends_keep_a_path_or_the_node_where_they_met` (core unit) |
| a version made of lists has IDs that sort as text | `algorithms::ordered::tests::a_version_of_lists_has_their_edges` (core unit) |
| cliques that another one contains count as maximal | `algorithms::ordered::tests::cliques_are_the_maximal_ones` (core unit) |
| a node that has led back to the start stays locked (cycles are missing) | `algorithms::ordered::tests::simple_cycles_are_all_of_them_once` (core unit) |
| the edges that lead to a cycle count as a part of it | `algorithms::ordered::tests::searches_along_edges_follow_each_one_once` (core unit) |
| an order of a graph with a cycle counts as complete | `algorithms::ordered::tests::topological_sorts_are_all_orders_that_no_edge_leads_back_in` (core unit) |
| a surfer at a node without edges is lost (the ranks add up to less than 1) | `algorithms::ordered::tests::power_iterations_end_at_a_fixed_point` (core unit) |
| every way to a node gets the same share of the paths behind it | `algorithms::ordered::tests::betweenness_counts_the_shortest_paths` (core unit) |

It also runs the quick property campaign against one mutant and checks that the campaign fails and
writes minimized reports, and that the promoted reductions fail on that mutant.

This is a part of the full profile, and takes about four minutes in CI.
That each mutant still applies to the sources, that its test exists and that this table lists it is
checked in the quick profile (`tests/scripts/test_mutation_controls.py`), and so is that nearly all of them
share the build and that the changelog and this page state their number (`tests/scripts/test_documents.py`).

## Python-specific checks

- `mypy.stubtest` compares `python/chronograph/_native.pyi` with the compiled module on every tested
  interpreter (`scripts/stubtest-allowlist.txt` lists the typing-only aliases).
- `mypy --strict` checks the package, the examples and the Python tests, which therefore also act as
  typed consumers of the stubs.
- Deprecation warnings: the test suite, the acceptance tests and the examples were run with
  `-W error::DeprecationWarning -W error::PendingDeprecationWarning -W error::ResourceWarning`
  (examples and acceptance with `-X dev -W error`) on CPython 3.11 and 3.15 without findings.
- Free-threaded builds: `test_threads.py` checks that importing the extension keeps the GIL
  disabled and stresses one shared `Graph` from eight threads.

## Continuous integration

`.github/workflows/ci.yml` and `.github/workflows/macos.yml` (read-only token, actions pinned by
commit SHA) run for pushes to `main`, for every pull request and on manual dispatch; a push to
another branch runs nothing until a pull request is opened for it.

The jobs of `ci.yml` run the parts of the profiles side by side; its matrix says which job runs what. On Ubuntu they
run every part of the full and of the dist profile (`cargo-llvm-cov` 0.9.4 and `cargo-audit` 0.23.0 are installed from
their release archives after a SHA-256 check), except for `ffi`, which the wheel for CPython 3.13 repeats with more
packages to compare with. On Windows (MSVC) they run what can have another result there: lints, tests, optimized tests,
documents, rustdoc and doc tests, wheels and the crate. No part runs twice on a system.
NetworkX's own tests run with the wheel for CPython 3.13 on Ubuntu, for about two minutes.
The wheels are tested on CPython 3.11, 3.12, 3.13, 3.14, 3.15, 3.14t and 3.15t on Ubuntu and Windows, and on 3.11,
3.14t and 3.15 on Ubuntu arm64. A job builds a wheel once and tests it on every version that would install it; only
the `cp311-abi3` wheel for Windows is built by two jobs, which share its four versions. `macos.yml` has one job, which
does what the ones for Windows do, for CPython 3.11, 3.14t, 3.15 and 3.15t on macOS arm64. So every OS/architecture
builds and installs each wheel family (`cp311-abi3`, `cp314-cp314t`, `cp315-abi3.abi3t`) under a matching interpreter.

One more job of `ci.yml` does what is no part of a profile. It runs the GPU kernels' tests on Mesa's software Vulkan
driver (lavapipe) with `CHRONOGRAPH_REQUIRE_GPU=1` and a small GPU benchmark, and builds and tests `chronograph-core`
with the oldest Rust that it supports (1.88.0). `pages.yml` builds the real `wasm32` module, runs it under Node.js,
makes the site with the data of the demos and checks its pages in a browser; for `main` it deploys them.

GitHub runs twenty jobs at a time for the account, and the three workflows have twenty together, so no job of a push
waits for another one. `tests/scripts/test_ci_matrix.py` checks all of that: the parts, the versions, the families and
the number of jobs. Evidence directories are uploaded as workflow artifacts (`evidence-<job>-<runner>`). Every job
has a time limit that leaves room for steps that hang until their own (the same test compares the two), so that it still
runs its other steps and uploads its evidence. How long all of it takes, and what it took before, is in
[decision 113](decisions.md).

GitHub's macOS arm64 runners are scarce. A job that none takes within about twenty minutes ends
without having started ("The job was not acquired by Runner of type hosted even after multiple
attempts") and fails its run. `.github/workflows/retry.yml` then starts it again, at most four
times, unless any job of the run really started and failed or the branch has a newer run of the
workflow: a red run that stays red has a failure to look at ([decision 75](decisions.md)).

The long benchmark study is not part of pull-request checks (`.github/workflows/bench.yml` runs only
on manual dispatch). Its `stream` profile runs two small windows, then three hours of
[mixed shortest-path updates](performance.md#mixed-updates-on-one-history). Each run has a
`manifest.json`, the edits, probes, times in nanoseconds, rebuild counts and memory in bytes in
`windows.jsonl`, a `summary.md` and `SHA256SUMS`. The `preflight` profile runs the smoke and
standard benchmarks and the standard comparison with NetworkX for the
[release checklist](release-checklist.md). Neither profile publishes anything.
Observed runs are recorded in [`STATUS.md`](../STATUS.md); a platform is only
reported as verified after a run was observed.
