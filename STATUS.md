# Chronograph delivery ledger
Evidence-backed status. Superseded results are marked *stale*. Benchmark data live under the ignored `build/bench/` of the machine
that measured, raw logs of local runs under `build/evidence/`. The logs from before 2026-12-31 were deleted on that day, to free the disk.
A path to one of them still names the run that a result comes from, but the result can only be repeated and not looked up any more. The
runs of the CI can be looked up: GitHub keeps their logs and evidence for 90 days.

## Release 0.5.0 (published, 2027-01-01)

The first version on [PyPI](https://pypi.org/project/chronograph-vg/0.5.0/) and [crates.io](https://crates.io/crates/chronograph-core/0.5.0), with a
[release](https://github.com/yoichiozaki/chronograph/releases/tag/v0.5.0) on GitHub. The owner agreed to publish 0.5 if hours of updates show no problem.
They showed none, and he approved both uploads.

| What | State | Evidence |
|---|---|---|
| Three hours of mixed updates (#1010) | PASS | run 52903904772 at c001ccc1: 10,801 s, 6,152,000 changes for each policy, every probe equal, and all distances equal to NetworkX 3,076 times. p99 3,666 µs by default and 24 µs with `dynamic`, 3,076,000 and 54 rebuilds, at most 67.1 and 67.3 MiB after each cut of the history |
| Benchmarks of the release | PASS | run 52903904827 at c001ccc1: `smoke` and `standard` with 360 processes each, 11 of 11 tests, and 22 algorithms compared with NetworkX. Adverse cases are [in the tables](docs/performance.md) |
| Pages, changelog, manifest of the crate | done | `scripts/release_ready.py` finds nothing that still says that there is no release |
| A wait of two minutes for the lock of a collection (#1015) | corrected in #1016 | It had failed a test on a busy Windows runner. Four copies of the test program at once on four such runners: a `RepositoryLockedError` in 38 of 44 runs before (run 52936163188), in none of 48 after (52955415810, 52965263916). A collection holds its lock for 7.6 s at most, and it was 64.7 s |
| Workflow for the upload | done | `publish.yml` ([decision 139](docs/decisions.md)); its environments ask the owner. A trial without its uploads passed with the candidate of run 52863921573: run 52936235439. Since then it goes on with an interrupted upload, file by file, which has tests of its own |
| Commit of the release, dfd99c1b (#1014) | PASS | all 20 required checks (runs 52974369099, 52974369104, 52974369089) and the candidate for all eight platforms (run 52974373892) |
| Upload | PASS | run 53062737942, after one without an upload (53061342083): 25 files on PyPI with attestations of `publish.yml`, the crate, and the tag `v0.5.0` with checksums and provenance |
| What the registries have | PASS | names and SHA-256 of all 25 files and of the crate are those of the candidate; docs.rs has built the documentation |
| Installation from PyPI | PASS | `pip --isolated install chronograph-vg==0.5.0` into an empty environment (CPython 3.13.17, Windows x86-64): `acceptance/test_public.py` 8 of 8, and `examples/quickstart.py` |
| crates.io without a token | open | only the owner can add the [trusted publisher](docs/release-checklist.md#publishing) and delete the token. The next version needs it |

The run of CI for the merge into `main` (53061328147) was cancelled so that the upload got a runner. The same files had passed in the runs above.
Next command: none for 0.5.0. The next change of the library [raises the version](docs/release-checklist.md#publishing).

## Checks of the whole library (complete, 2026-12-31)

The owner asked for a hunt for mistakes by three models (gpt-6.3-astra, Claude Opus 5.6, Gemini 4 Carbon), for what is missing and
what could be simpler, and for all of it to be done. Each reviewer had a part of the library and later that of another one: the
engine, the query languages, knowledge graphs, algorithms, the bindings, and the browser with the tools. They only read and ran
small examples. What they found became issues of the milestone "Checks of the whole library", grouped by files, so that several
people and cloud agents can work at the same time.

- **First round:** 158 findings in 29 issues (#750 to #764, #768, #773 to #783, #786 and #787), all corrected in #727. The harness for
  the W3C suites had skipped manifests without a name, and therefore all of SPARQL 1.0; its 484 tests are vendored and pass now.
- **Second and third round,** with exchanged parts: #807 to #814, #823, #824, #827, #828, #864 to #866, #887 to #889, #897 to #899 and #907 to
  #909. Fewer and smaller ones: most of them concern limits, arguments of the wrong kind and unusual directories.
- **What is missing, and what could be simpler:** #831 to #834, #839 to #843, #849 to #863, #870, #903 to #906, and the refactorings #880 to #886
  and #891. Decisions 130 to 133 say which way was taken where a choice was open.
- **How it was done:** a cloud agent (Claude Opus 5.6 or gpt-6.3-astra) worked on each issue. The changes were read, some corrected, and
  merged into a branch whose pull requests start no CI. Twice a branch with all of them went through the whole CI into `main` (#932, #1007).
- Two naive interpreters, for SPARQL and for Cypher, came out of the first round and are tests now (decision 127).

**First batch,** in `main` since 2026-12-30 (#932): the issues #827, #828, #831 to #834, #839 to #843, #849 to #852, #854 to #866, #870, #884, #886 to #890, #897 to
#899, #905 and #907 to #909.

**Second batch,** in `main` since 2026-12-31 (#1007): #853, #880 to #883, #885, #891, #895, #896, #903, #904, #906 and #936. A fourth round of the hunt looked at what
had been written since the third, and found few wrong results but some work that grew with the graph: #938 to #940, #945 to #947, #950, #953,
#954 and #959 to #961 (plans of queries) are done, and so is #957 (`https://`, and servers that check a push). The benchmark of #7, a million
vertices on every workload, ran on GitHub in one hour (run 52683125543: 360 processes, no failure, no mismatch;
[results](docs/performance.md#target-profile-a-million-vertices)).

**Fifth round,** about packs, `https://`, checks of a server and plans: the mistakes about servers are corrected (memory that grew with every
push, garbage collection, lost commits, `https://` that was slower than `http://` and lost numbers and exceptions). Done as well: #967
(`serve --shapes` and other commands), #968 (tokens with names, the end of a process), #970 (relationships by type), #965 (packs
after a loss), #969 (connections that stay open) and #966 (repairs in bulk, collections that need little space).

**Sixth round,** about the code of the fifth: thirteen mistakes in queries, all corrected. Five of them gave wrong or old answers: standing queries
that use a name again behind a projection, that merge graphs with blank nodes in common, and on undirected graphs that come to a relationship by a
lookup; and the parent of a version that a check has refused, whose rows came in a wrong order. Random tests cover these cases now. A run of the whole CI on the branch (52733576481, 2026-12-30, commit 0e4546a3) found four more:
a construct that Rust 1.88 does not know, Ctrl+C that was swallowed while an exception was looked at, reading on Windows that waited ten seconds
for a directory in the place of a file, and a test that macOS cannot do. What the reviewers found missing is done as #977
(`EXISTS` and `COUNT` in standing Cypher queries), #978 (smaller things of the query languages), #981 (relationships of one node by their type, and by
other properties) and #982 (one chain for trails, paths and lists). 212,000 answers of standing queries with
subqueries along random histories were compared with fresh ones before the merge, without a difference.

**Seventh round** (2026-12-31), about the code of the sixth. Gemini looked at repositories on disk and at connections, Opus at the answers of queries; the content filter
of gpt-6.3-astra stopped every attempt with that model. Seven mistakes in the first part (#985 and #986): one wrong bit at the end of a pack could cost the commits
behind it, and a push whose connection broke at the wrong moment said that it had gone through. Nine in the second, among them `max_rows`, which counted
other trails after an earlier statement had left an index, and a standing query that never came back because of one expensive subquery behind its page. While one of
them was corrected, another came up: a standing query with lists in lists could keep an old answer. The random comparisons find each of these in the old state now
(18 times in 1,113 histories, and 21 times in 45), and nothing in 200,000 answers of the new one. What was missing is done as #989 (subqueries within
subqueries in standing queries) and #990 (subqueries that are asked once). The comparisons ran again on all of it, with more than 350,000 answers. They found one more mistake, in a
correction of this round: an update that ran out of work inside the subquery of an aggregate counted that as a value that fails, and a debug build stopped there.

**Eighth round** (2026-12-31), by cloud agents that could build and run everything, about the newest code (#993 and #994). Random histories got small budgets, updates that
are stopped, parallel edges, and versions that are written anew. They found two more ways in which a standing query with subqueries kept something old: the answer of a subquery
within another one, if that stayed the same, and an error whose cause was gone. On Linux, 1,470 processes were killed while they worked on one repository. A lock could stay behind
that nobody could take over; nothing was lost. Two accounts, 390 trials on full disks, file systems without hard links, proxies that end connections and 208 interruptions showed
no further mistake (#1003), and neither did 230,000 versions of longer histories, 48,000 statements that keep an answer against the same ones that ask for every row,
and 320,000 comparisons of `COUNT` with a model (#1001). 84 mistakes were planted in the part that decides which conditions cannot fail: 78 are noticed now, and the
other six change nothing (#1005). The public API was read as a whole, and got one name for one thing (#995). A workflow makes everything that a release would
consist of, for eight platforms, and installs it in clean systems, without publishing anything (#999). Its first run (52820285198) made 24 wheels, the sdist and the
crate, and all of them passed their checks, on Linux with glibc 2.28 and musl 1.2, macOS 15 and Windows Server 2022, on x86-64 and ARM. The run on `main` at
41a0a914 (52863921573) passed all of it again; what `main` got after that concerns tests, workflows and documents only.

**Evidence:** #1007 passed CI (52853623281), macOS (52853623319) and Pages (52853623321) at 936c8a15, whose files are those of `main` at 41a0a914. The live pages were tried
afterwards: the playground with a query of the new kind, the Ontology Studio, the Resilience Lab, Constellation and the comparison side by side. Some tests had measured time so
closely that a busy runner could fail them; they wait longer or try again now.

**What is left:** no issue is open. #7 has run on GitHub. #3 asked for a build with MSVC on the owner's machine; it is closed without that, because this machine
has crashed under large builds and CI builds and tests with MSVC for every change. What follows is the release, above.

## Beside other tools (2026-12-29)

The owner wants a situation in which others can do what this library does, but only with difficulties that it solves, and in
which it gives something on top. He asked to find out whether that is so, to add what is missing, and to show it in the
documentation and on the site.

**Found out** by four surveys of more than eighty tools: their documentation, source code and package indexes. They asked
in both directions, so they also found what the users of those tools would miss here. That became issues (milestone "Beside
other tools"):

| Missing before | Now |
|---|---|
| a conflict could only fail a merge | `resolve=`: a side, or a function that decides (#717) |
| nothing stood between a writer and a shared branch | `check=` for `publish` and `transaction` (#718) |
| "since when?" had an answer for facts only | `query_history` for Cypher and SPARQL (#719) |
| no way to hand a version to SciPy, igraph and others | `to_csr` (#721) |
| most ontologies are `.owl` files | RDF/XML, read and written (#722) |
| what web services send | JSON-LD 1.1, without a network connection (#723) |
| standing queries in Cypher only | in SPARQL as well (#724) |
| Git merges graphs by lines | `python -m chronograph` `text`, `diff` and `merge` (#725) |
| code for NetworkX has to be rewritten | a backend for 247 of its functions, for which every version is a graph (#720) |

**Shown** on [a page](docs/alternatives.md) with nineteen jobs: how others do each, what is hard about that, what this library
does instead, what one gains, and when to take the other tool. `scripts/bench_alternatives.py` does most of them with fifteen
tools and compares the answers; CI does that with every push. The guide of each feature leads to its job. A
[live page](https://yoichiozaki.github.io/chronograph/demo/beside/) does one job twice at the same time in the browser.

**Measured** in run 52532748241 (AMD EPYC 9V74, medians of five processes), each against the fastest of the others:

| | Chronograph | The best of the others |
|---|---:|---|
| a scenario of ten changes, and which distances change | 0.043 ms | NetworKit 0.085 ms |
| one change of a stream, and a distance after it | 4.9 µs | NetworKit 4.1 µs |
| memory for one more version | 15 KiB | pyrsistent 13 KiB |
| what has changed between two versions | 0.0030 ms | SciPy 1.1 ms |
| one more version on disk | 1.4 ms | DoltLite 0.44 ms |
| betweenness from 100 nodes in a program for NetworkX | 90 ms | nx-parallel 3,607 ms |
| the answer of a query after a change: SPARQL, Cypher | 0.10 ms, 0.038 ms | Oxigraph 1.5 ms, Ladybug 2.1 ms |
| all inferences (OWL 2 RL), a SHACL report after a change | 0.51 ms, 0.011 ms | reasonable 128 ms, pySHACL 181 ms |
| all distances, PageRank in a graph that does not change | 7.5 ms, 11 ms | NetworKit 5.2 ms, 2.5 ms |

Measured again on 2026-12-31, after the checks of the whole library (run 52847177176, on an older processor, AMD EPYC 7763). The page and the README have these numbers.
Everything takes longer there, and the ratios are about the same: a scenario takes 2.3 times less than with NetworKit, a difference 450 times less than with SciPy, the
answer of a query after a change 14 and 41 times less than with Oxigraph and Ladybug, all inferences 310 times less than with reasonable.

- **What others do better** stands on the page with the names of the tools: age, size beyond memory, SQL, clusters, speed on
  one graph that does not change (NetworKit), OWL 2 DL, large integer programs, drawing.
- **What the measurements taught.** Several first versions were unfair, some in our favour: distances taken as a Python list
  from NetworKit, functions of others that the table said do not exist, a statement in Cypher there and direct calls here
  (#740, #741). And the memory of one more version was 24 KiB in one run and 2.6 in the next, because fifty small versions do
  not show in the memory of a process.
- **Two reviews of the new code**, by gpt-6.3-astra and Gemini 4 Carbon, had 19 findings, of which 18 were right (#728 to
  #742). The worst: a merge that had settled a conflict brought back what others had taken back when it was rebased or
  published (#730), and merges of files lost a blank node or an annotation (#737). One is what the standard wants (#734).
- **A second round** showed that the fix of #730 was the wrong idea (#743): the decisions of a merge were searched, and in
  eleven kinds of histories not found, or found where they did not belong. Now they are not needed: what a merge has instead
  of its first parent's side holds wherever both sides have what they had. A random test compares that with its definition,
  value by value. It found nine mistakes in the new code as well.
- **A third round** (#745) showed that this test was too kind: its histories had one merge, and a question of any kind
  excused what followed. The reviewer found eight more kinds of histories. Now lines of commits merge each other with any
  decisions, and four rules must hold whatever has happened: beside something unrelated everything comes out as it was and
  nobody is asked, an answer stands, what nobody has known does not go without a question, and what the caller has refused
  does not come back. That is a strong test. In ten campaigns on the machines of the CI, with more than eighty million
  histories (runs 52463648697, 52475115634, 52479490814, 52483078533, 52489976206, 52498794600, 52513947705, 52527423727,
  52537982106 and 52544941870), it found twelve more mistakes in the new code, most of them one in a million, and one in
  merges without any conflict (#747). The last two are #772: the correction of one was the other. With both corrected, the
  same histories pass (run 52554982659).
- **The models from before** (decision 101) had run with 160 histories. With 100,000 (runs 52509089515 and 52518754338) they
  found six more kinds of cases (#749), of which two are older than this work: a merge that a repository loads could take part
  in later merges in another way than the one in memory. In the runs 52527414493 and 52537971972, 108,000 more histories for
  each of the four models agree, and 30,000 in run 52554991880, after one of the run before had shown that a property of the
  model excused too little. CI has 2,000 now.

**Evidence.** Commit `b92e7811` has passed CI (run 52532242020, 18 of 18 jobs: the comparison with all fifteen tools, wheels
for three systems, and every mutation control among them) and the checks of the site in a browser (run 52532241985). The runs
of the commits after it are named in pull request [#727](https://github.com/yoichiozaki/chronograph/pull/727).

## Faster tests and CI (complete, 2026-12-29)

The owner asked for faster tests and CI. What a push costs, in minutes:

| | Before (`bb4583f8` on `main`) | Now (pull request [#714](https://github.com/yoichiozaki/chronograph/pull/714), `1ed51ef` and `1bef067`) |
|---|---:|---:|
| `ci.yml`, until its last result | 92 (run 52251546087) | 12 and 13 (runs 52334839450, 52349840829) |
| its jobs: their number, their work together, the longest one | 27, 940, 68 | 18, 131, 12 |
| `macos.yml`, the job; its wait for a runner comes on top | 118 (run 52251546062) | 40 and 32 (runs 52363187655, 52365601693) |
| `pages.yml` for a pull request | 13 (run 52251545959) | 10 to 12 (runs 52331799628, 52349840940) |

| What takes the time | Before | Now |
|---|---:|---:|
| 293 mutation controls, now 294 | 4 jobs with 42 to 49 min | 3.7 min |
| Tests in release mode, Linux: build and run | 1,129 s | 229 s |
| A wheel, Linux and Windows | 320 s, 408 s | 93 to 157 s, 175 to 295 s |
| Unoptimized native tests, Windows, without the build | 649 s | 330 s |
| Python suite, Linux: with all random cases, with a quarter of them | 250 s | 94 s, 73 s |

- **The same is tested.** 1,455 native tests on Linux and 1,460 on Windows (one more than before, #715), 834 Python tests on
  all seven interpreters on Linux and Windows, three on ARM and four on macOS, the acceptance contract 8 of 8 on each,
  every wheel on every system, all mutants, 97.09% line coverage (before: 97.10%). [Decision 113](docs/decisions.md) says how
  that is faster, what was measured and rejected, and which random cases run where.
- **What it costs.** Wheels are compiled in four parts, and the library's benchmarks take 1.1% longer (geometric mean of 22
  cases; 1.7% for 14 others), maximum flows 2 to 7%. One line in `Cargo.toml` (`codegen-units = 1`) takes that back.
- **Found on the way.** Tests that run side by side get less of the processor, and that showed:
  - a defect of the library (#715): two writers that create refs which exclude each other could drive each other round in
    circles until one failed with "No such file or directory";
  - six tests that relied on something to happen within a fraction of a second or a hundred attempts, one of which kept
    its process from ending, and two that compared the time of a short run with that of a long one, which a busy machine
    does not slow down alike (one failed on macOS, run 52337502337);
  - a test that could not fail: `test_native_work_releases_the_interpreter` counted also during a call that keeps the
    interpreter. It has a probe with a control now.
- **Runs under load**, with up to twice as many processes as processors: 180 times the Python suite (runs 52308454811,
  52311003066, 52324951574), of which seven failed, and 42 times the Rust tests (runs 52311745477, 52349813760), of which
  two failed, all for the reasons above. After the repairs the Python suite 60 times (run 52340126735) and the Rust tests
  30 times (run 52355490196): none failed.
- The twenty jobs that GitHub runs at a time are for the whole account. While another repository uses them, those of a push
  wait: up to 12 minutes in run 52365601653, which took 18.

Evidence for `main` at `6f31f50`, the merge of #714: CI run 52365601653, 18 of 18 jobs pass. Pages run 52365601669: deployed
after its checks. macOS run 52365601693: pass.

## Four reviews by two models (complete, 2026-12-28)

The owner asked for two models, gpt-6.3-astra and Gemini 4 Neon, to look for anything that is left to do, for their
findings as issues, and for all of them to be dealt with (milestone "Two-model review of 0.5"). Each round looked at what
the one before had changed.

| Round | Commit | Findings | High priority | Issues |
|---|---|---|---:|---|
| 1: the whole repository | `59c0f32` | 217 (astra 158, Neon 59; 28 of them by both) | 66 | #273–#461 |
| 2: what the fixes had changed (70,000 lines) | `7f10af2` | 88 (astra 76, Neon 12) | 19 | #463–#541 |
| 3: what the second fixes had changed (49,000 lines) | `364435b`, `048cf38` | 74 (astra 68, Neon 6, one of them wrong) | 16 | #542–#610 |
| 4: what the third fixes had changed (22,000 lines) | `d5248df` | 67 (astra 59, Neon 8) | 27 | #613–#679 |
| Closing check: whether the fourth fixes are right (12,000 lines) | `29f70d9` | 18 (astra 15, Neon 3) | 1 | #695–#712 |

All of them are closed, and so are those that came up on the way: a merge after an earlier merge compared with too old a
version (#462), merges of RDF versions left terms without triples or found conflicts that RDF does not have (#611), on a
busy Windows machine an operation on a repository could fail with "Access is denied" (#612), ten during the fourth round
(#680, #685 to #691, #693, #694), and one beside the closing check (#713).
#3 and #7 stayed BLOCKED then: they need a machine with Microsoft's C++ tools, and one that nobody else uses. (Both are closed since 2026-12-31, see above.)

- **How far the reviews have converged.** In the engines and the query languages the fourth round found two defects (#623,
  and a sentence about blank nodes, #650) and the closing check one, in their newest part: after two crossed merges of RDF,
  the next merge could find a conflict without a reason (#712). 16 findings of the fourth round concern the stopping of long calls,
  which nobody had reviewed before; the closing check found nothing left there. All others are about the pages, the
  Python package, the scripts and the documents, where each round still found something. In the closing check that was
  mostly what classes of one's own (that inherit from `dict`, `list` or `str`) make of a value. Its fixes have been
  checked by their tests, by whoever merged them and by CI, not by the two models again.
- **Refused work.** The service that runs astra refused parts of it with "flagged for possible cybersecurity risk": the core
  of the library in round 2 (twice), the query languages in round 3 (twice, after 20 and 9 minutes) and the pages (once).
  Neon took over what was left; astra did the pages after the request had been put in other words. In round 4 it refused
  the stopping of calls after nine findings, and Neon went on there.
- **Wrong or half right.** Times that name one instant in two time zones are two values in OWL 2 (section 4.7 of its
  specification has the same example), so that finding was not filed. Where a solution differs from the proposal, the
  issue says so (#283, #462, #474, #536, #538, #540, #696).
- **Our own fixes had defects, too.** The later rounds found most of them, and CI some more: a stack overflow in debug
  builds with Microsoft's tools, an error code that only macOS has, a half-made copy of a repository on a slow ARM
  runner, and mutation controls that later changes had made powerless. A test that round 3 had brought found an
  older defect (#612) when it failed once on a slow Windows runner. Windows deletes in two steps, and nobody can open the
  file between them; a writer that lost the processor there kept others out for 2.7 seconds in an experiment, and they
  gave up after one.

What had been wrong, at its worst:
- **Data lost or changed.** `publish` brought back what somebody else had deleted (#275). A SPARQL update that inserted a
  blank node erased attributes, nodes and weights (#341). `save(3, path)` replaced a snapshot with one invalid byte
  (#398). Ontology functions made snapshots that cannot be read (#464). `from_arrow` used the values of another
  dictionary (#467), cut names at a NUL, which made an attribute the weight (#470), and made negative numbers of large
  ones (#666). `gc(keep_commits=None)` removed every commit without a ref (#665). A statement that Ctrl+C ended while its rows were
  handed over stayed in the workspace (#614), and a writer that had been cancelled published all the same (#620). The Studio
  resolved a conflict over newer edits (#585) and deleted an annotation that nobody had seen (#624).
- **Crashes.** Deep nesting in SPARQL, Cypher, Datalog and regular expressions overflowed the stack (#428, #432, #434,
  #438), large numbers in a linear program ended in a panic (#276), and a matrix that does not fit into memory (#680) or
  a cancellation token handed on from block to block (#619) ended the process.
- **Wrong answers.** An assignment changed when its costs were rescaled (#281), a count of spanning trees was off by a
  factor of 2,048 (#284), a linear program accepted an infeasible solution (#387) or used one coefficient for every
  variable (#639), and SHACL passed what fails (#466, #543).

What came on top: calls that Ctrl+C or a time limit stops and leaves nothing half-done, SPARQL 1.2 (triple terms and
annotations), SHACL constraints written in SPARQL and recursive shapes, tables and data frames through Arrow, rdflib
graphs, indexes for lookups in Cypher, exact linear programs at the speed of floating point, merges that know earlier
merges, `implied_nodes` for RDF, in which every annotation is an element of its own, and change feeds of every index
([changelog](CHANGELOG.md)).

| Check | At `59c0f32` | Now |
|---|---:|---:|
| Native tests (`cargo test` on Windows, 5 ignored) | 881 | 1,459 |
| Python tests (CPython 3.13, 1 skipped) | 524 | 834 |
| Mutation controls, each caught by a named test | 116 | 293 |
| Checks of the pages in a browser | 117 on three pages | 529 on six |

**Large runs happen in CI only since 2026-12-28.** The owner's machine had crashed twice, both times right after its
virtual memory was used up: by a Python process of this session with 84 GB on 12-27 at 04:55, and by the sync service of
OneDrive with 92 GB on 12-28 at 06:52 (Windows event log). So nothing was built or tested in full on it for the
last fixes. [CONTRIBUTING](CONTRIBUTING.md#workflow) says what to run at home and how to fetch what CI has built.

Evidence, pull request [#692](https://github.com/yoichiozaki/chronograph/pull/692) with the fixes of the fourth round and of the closing check:
- `6ac779b`, the last commit that changes the library: **CI run 52239979698, 27 of 27 jobs pass**, the full profile with
  97.10% line coverage of the core (87,038 of 89,635 lines) and all 293 mutation controls among them. Pages run 52239979546:
  pass. Its macOS run (52239979588) was still going on when this entry was written.
- `08e2c80`, without the fix of #712: CI run 52227574936, 27 of 27 jobs pass.
- `29f70d9`, which the closing check looked at: CI run 52209470425, 27 of 27 jobs pass, with 400 random histories for each
  model of merges and 292 mutation controls; macOS run 52209470422 and Pages run 52209470449: pass.
- Two oracles in Python, written from the documents alone, agree with the merges of annotated RDF: 18,000 with one
  common version, 16,000 after branches had merged each other again and again, 7,000 after crossed merges.
- [`IN` with long lists](docs/performance.md#lookups-by-property-and-label) (#688, #693), measured with the wheels that CI had built.
- Not explained: a copy of a repository over HTTP failed once, within two seconds, in a debug run on the owner's machine, and
  the text of the error is lost. 10,000 copies in loops did not fail there, from up to eight processes at once.

Evidence for `main` before that:
- `a6019ac`, which has the fixes of the first three rounds: CI run 52114931801, 27 of 27 jobs pass. macOS run 52114931813: pass.
  Pages run 52114931937: deployed after its checks.
- `d5248df`, with the fix of #612: CI run 52151201744, 27 of 27 jobs pass. macOS run 52151201688: pass. Pages run 52151201758: deployed.
- [0.5 beside 0.4.0 in one night](docs/performance.md#05-against-040), at `03f7377`: shortest paths and connectivity take as long as
  before (geometric means 0.98 to 1.01), and the speedups of the other indexes changed by −20% to +11%, all but one: a
  maximum flow follows deletions on the grid 5,573 instead of 2,746 times as fast as it is computed anew (#675).

Next commands: `gh run list --limit 5` after a push; `python scripts/bench_indexes.py --profile standard` for the speed of the
indexes, on a machine that has nothing else to do; `python scripts/decisions.py --sort` after merging branches that add decisions.

## Icon (2026-12-26)

The owner asked for an icon of the project, placed in the README, on the documentation site and wherever else it belongs
(decision 77).

| Item | State | Evidence |
|---|---|---|
| The drawing, `site/assets/icon.svg`: a stopwatch that is a graph | done | chosen from 36 candidates in five rounds, each looked at from 16 to 128 pixels and more on light and dark |
| README; header and tab of all 34 pages of the site; home screens; cards of shared links; Rust API | PASS | `tests/site/test_build_site.py`: 10 tests, two of them new; 4 of 4 deliberate omissions caught |
| No page makes a browser ask for `/favicon.ico` any more, which was a 404 on the live site | PASS | the three page checks (27, 52 and 38), whose harness no longer excuses that request |
| The picture of Constellation in the README shows the icon | done | taken again from the running page: 52,100 versions per second |
| GitHub's own preview of links to the repository | BLOCKED | GitHub has no interface for it: Settings, General, Social preview, upload `site/assets/card.jpg` |

Local verification: `python scripts/verify.py --profile quick` PASS 18/18 (`build/evidence/quick-20261225T181502Z`), the
documentation gate of CI, and `node tests/wasm/smoke.mjs` (28 + 8 + 20 checks).

Evidence for `main` at `40c3316`:
- CI run 51828883104: 23 of 23 jobs pass. macOS run 51828882917: pass. Pages run 51828883006: deployed after 10 tests of
  the builder and the three page checks.
- The live site: all 34 pages name the three files for tabs and home screens and show the icon in the header, every file
  answers with 200, and the three crates of the Rust API show it. The README on GitHub was looked at in light and dark:
  the first version stood across the line below the title, so the icon now stands beside the introduction.

Next command after changing the drawing: `node scripts/icons.mjs`.
## Constellation: a version per event (2026-12-25)

The owner wanted to see a graph that changes far more violently and often, because that is what the library is for.
The demos so far commit once per simulated day or once per click.
[#271](https://github.com/yoichiozaki/chronograph/issues/271) adds a satellite network that runs live in the
visitor's browser: every event is a commit, and the fastest routes are exact in every version (decision 76).

| Item | State | Evidence |
|---|---|---|
| `Snapshot::without_history` (Rust, Python, WebAssembly): the same content as a new root in O(1), indexes move across, `diff` still works | PASS | 10 Rust and 4 Python tests; 200,000 versions need no more memory than the first 20,000 |
| WebAssembly `advance` (many commits, indexes through every version) and `paths_changes` | PASS | 6 Rust tests and 2 checks on the real module: one request does what the calls one by one do |
| 221 instead of 270 bytes per version | PASS | [performance](docs/performance.md#a-version-per-event-05) |
| 3 new mutation controls, 116 in all | PASS | `build/evidence/mutation-controls-20261225T122558Z`: all three caught |
| The model in JavaScript (`orbits.js`) and in Python (`examples/constellation.py`), no shared code | PASS | the same first 3,407 events, byte for byte; a geometry test found laser links that led through the Earth, which are gone |
| Versions, clock, rewinding and branches (`network.js`) | PASS | `node tests/site/constellation.mjs`: 15 tests against independent computations; 35 of 37 hand-written mutants caught, the other 2 change nothing |
| The page | PASS | `node tests/site/constellation_browser.mjs build/site`: 27 checks; 17 of 17 runs with a graphics card, 12 of 12 without one on four and two slow cores; 5 of 5 mutants of the drawing caught. By hand in Firefox 162 and WebKit 27.2 (Playwright's builds): both keep up with 30 times real time |
| Hours on end | PASS | four hours of network time under Node.js, 24.5 million versions: 116.1 MiB in the engine after the first half hour and after the last, the same speed, no table wrong |

Measured on performance cores (i7-12700K, Windows 11), one thread, exact routes included:

| | per version | versions per second | routes from scratch |
|---|---|---|---|
| Rust | 3.1 µs | 259,000 | 346 µs |
| Python | 5.3 µs | 189,000 | 386 µs |
| WebAssembly in Node.js, orbits included | 5.0 µs | 181,000 | 526 µs |
| The page in Chrome, as fast as it goes | 5.4 to 6.6 µs | 130,000 to 147,000 | 580 to 617 µs |
| The page in Chrome at 30 times real time | 6.4 to 7.4 µs | 51,000 to 51,500 | 568 to 585 µs |

Found on the way:
- Without a graphics card the processor drew the globe and took the cores away from the engine: 6,000 versions per
  second on four slow cores with Windows' software renderer. The page now draws less there and makes 46,000.
  Running the page check as the CI machine would, without a graphics card and on slow cores, showed this.
- Firefox and Safari have clocks that tick once per millisecond, and the page showed no time for a table from scratch
  there. It now computes four tables in a row and averages.
- `a_full_server_answers_busy_and_clients_retry` (`tests/remote.rs`) failed in about half of the runs on this machine:
  its raw probe raced with the server closing the connection. The probe retries now; 12 of 12 runs passed.
- CI run 51802034517 on `c40ec70` passed 22 of 23 jobs and failed in the full profile, after 57 minutes: a cleanup in the
  WebAssembly crate had changed the line that one of the older mutation controls replaces, so that control could not be
  applied. I had run only the three new ones here. The other 115 were caught. The control is repaired and caught
  (`build/evidence/mutation-controls-20261225T162308Z`), and `tests/scripts/test_mutation_controls.py` now says within a
  second, in the quick profile, when a control no longer applies, names no test or is missing from the documentation.

Local verification:
- `python scripts/verify.py --profile quick`: PASS 18/18 (`build/evidence/quick-20261225T163436Z`), 881 Rust tests passed, 5 ignored.
- `--profile dist --pythons 3.13`: PASS 24/24 (`build/evidence/dist-20261225T130907Z`), 524 Python tests ran, 1 skipped.
  Only the README, documentation, `scripts/build_site.py` and `tests/site` changed after it.
- The CI documentation gate (`RUSTDOCFLAGS=-D warnings cargo doc ...`): pass.
- `node tests/wasm/smoke.mjs`: 28 + 8 + 20 checks. On the built site: Resilience Lab 17 tests and 52 checks,
  Ontology Studio 38 checks.

Evidence for `main` at `45ca988`:
- **CI run 51815648406: 23 of 23 jobs pass.** The full profile passed 49/49 (`full-20261225T163758Z`): 1,000 + 1,000
  histories, 116 of 116 mutation controls caught (2,252 s), 94.65% line coverage (60,644 of 64,073 lines), 524 Python
  tests.
- **macOS run 51815648480: pass**, on the second attempt. No runner took the first; Retry started it again by itself.
- **Pages run 51815648419** ran the 15 tests and 27 checks on the runner, whose page made 43,200 versions per second
  without a graphics card, and deployed the site.
- **The live page** (headless Chrome, 1440 × 900): running after 0.8 s; 51,800 versions per second at 30 times real time
  and 133,900 as fast as it goes; in a storm 3,174 satellites were gone on the branch, 110 cities 25.03 ms further away
  and 9 cut off; no table differed from a fresh one. On 390 × 844 it made 51,300, and the number stands on the first
  screen. The only failed request was the domain's `/favicon.ico`, which no page names.

Next commands: `node scripts/bench_constellation.mjs` and `python examples/constellation.py --seconds 60` for the
measurements; the page checks as in docs/verification.md.
## CI: macOS runners (2026-12-23)

The CI run of `bb6886c` (51229565867) was red: four of its five macOS jobs were never taken by a runner. No test had
failed. The same had happened to every first attempt since 2026-12-21 21:12 UTC (15 runs, 44 of 75 macOS jobs), and I
had started the jobs again by hand each time instead of fixing it. A second attempt of this run lost three of four.

| Item | State | Evidence |
|---|---|---|
| One macOS job in a workflow of its own (`.github/workflows/macos.yml`), same checks as before | PASS | trial run 51321327535: the dist profile for CPython 3.11, 3.14t, 3.15 and 3.15t took 27 minutes on one runner and left 91 GiB of disk; its native tests passed too, but the trial's cut-down `ci.yml` failed the layout self-check |
| `.github/workflows/retry.yml` starts jobs again that no runner took, and nothing else | PASS | run 51332798811 (five probe jobs): one got no runner, Retry started it again after the first attempt, and the second passed; Retry was called again at its end and had nothing to do. Its script, run against past runs without the final command, leaves every run alone in which a job started and failed |
| Layout self-check (`tests/scripts/test_ci_matrix.py`) | PASS | 5 tests; macOS keeps every wheel family and every native command, and one job only |

With the macOS job still inside `ci.yml` (`6e33c31`, run 51329198418) it got no runner either, and could only have been
started again after the full profile, over an hour later. Hence the separate workflow (decision 75). Local:
`python scripts/verify.py --profile quick` PASS 18/18 (`build/evidence/quick-20261223T125739Z`). The runs of the commit
that adds this entry are the first with the final layout.

Next command: `gh run list --limit 5` after a push; a run that stays red has a real failure.

## Resilience Lab playback (2026-12-23)

The owner found the Resilience Lab hard to follow without motion along a time axis. The page showed results
only. [#270](https://github.com/yoichiozaki/chronograph/issues/270) makes it play what the model computes
(decision 74).

| Item | State | Evidence |
|---|---|---|
| Model (`examples/resilience_lab/replay.py`): simulated years, overlapping damage day by day, goods by the quickest routes, courses of all 2,000 events | PASS | 8 new Python tests with independent oracles (41 in the file); 19 of 19 hand-written mutants caught |
| Playback logic (`site/demo/resilience/timeline.js`), no DOM | PASS | `node tests/site/resilience_lab.mjs`: 13 tests on a report checked by hand, 4 more on the real report (every event on both networks, the three years) |
| Page: Replay view, transport with a time axis, goods and hazards on a canvas; Events, History and Plan play too | PASS | `node tests/site/resilience_lab_browser.mjs build/site`: 52 checks in Chrome (51 at `10a1cbf`; the finger on the time axis came after); 20 of 20 hand-written JavaScript mutants caught by one of the two scripts |
| Shared browser harness (`tests/site/browser.mjs`) | PASS | the Ontology Studio check runs on it, 38 of 38 |
| Workflows | PASS | CI's `wasm` job runs the playback logic; Pages ran it on the fresh report and both browser checks (51 and 38) on the runner's Chrome before deploying `10a1cbf` |

Measured locally (i7-12700K): the data script takes 107 s (25 s for the replays) and the report 803 KiB, 167 KiB
compressed; the page plays at 57 to 60 frames a second in headless Chrome. The 2,000 events, the risk and the annual
figures of the report equal those of the deployed site (Linux), row by row.

Local verification:
- `python scripts/verify.py --profile quick`: PASS 18/18 (`build/evidence/quick-20261223T001607Z`).
- `--profile dist --pythons 3.13`: PASS 24/24 (`build/evidence/dist-20261223T001909Z`), 515 Python tests ran, 1 skipped; `mypy --strict` over the examples and tests.
- `node tests/wasm/smoke.mjs`: pass.

Evidence for `main` at `10a1cbf`:
- **CI run 51208175045: 28 of 28 jobs pass.** Two macOS jobs had to be started again (one of them twice), because no
  macOS arm64 runner was available.
  - The full profile passed 49/49 (`full-20261223T002725Z`): 1,000 + 1,000 histories, the 113 mutation controls
    (2,247 s) and 94.64% line coverage (60,578 of 64,011 lines); 515 Python tests.
- **Pages run 51208174968** built the report on Linux in 160.8 s and deployed the site.
- **The live page** (headless Chrome 1440 × 900): ready after 1.1 s; the typhoon played by itself, 4,382 pallets a day
  missing from the strike on, 759 from day 3; the switch to the plan showed every delivery arriving; the disaster
  year played its 26 days with events. The only failed request was the domain's `/favicon.ico`, which no page names.

Next commands: `python scripts/resilience_data.py`, then `python scripts/build_site.py`, then the three `node tests/site/*.mjs`
scripts (docs/verification.md).

## 0.5 roadmap: knowledge graphs, live queries, exact optimization (complete, 2026-12-23)

The owner asked for ambitious extensions, filed as issues and implemented. The roadmap is
[#258](https://github.com/yoichiozaki/chronograph/issues/258) (milestone `0.5.0`). It grew out of an
ontology-integration experiment on the 0.4.0 wheel with rdflib 7.6.0. The experiment showed what
already works:
- strong components gave equivalence classes;
- `reaches` gave entailed subsumptions;
- disjointness combined with reachability found unsatisfiable classes;
- `policy="dynamic"` updated incrementally after a fix;
- three-way merges reported the curators' conflicts;
- a Turtle round trip reproduced the `content_digest` once edge attributes were excluded.

It also showed what was missing: RDF I/O, reasoning, validation, alignment and SPARQL.

| Item | Wave | Decision | State |
|---|---|---|---|
| [#259](https://github.com/yoichiozaki/chronograph/issues/259) RDF 1.2 interchange, RDFC-1.0 | 1 | 64 | merged (`92c47fb`) |
| [#260](https://github.com/yoichiozaki/chronograph/issues/260) Incremental Datalog | 1 | 65 | merged (`84d5088`) |
| [#261](https://github.com/yoichiozaki/chronograph/issues/261) Cypher updates and read pipeline | 1 | 66 | merged (`7ded3aa`) |
| [#262](https://github.com/yoichiozaki/chronograph/issues/262) Exact LP, multicommodity flows (#257) | 1 | 67 | merged (`5d4543e`) |
| [#263](https://github.com/yoichiozaki/chronograph/issues/263) Ontology toolkit (RDFS / OWL 2 RL, alignment, repair) | 2 | 68 | merged (`6c8c7bb`) |
| [#264](https://github.com/yoichiozaki/chronograph/issues/264) SHACL Core, incremental | 2 | 69 | merged (`d87e8d5`) |
| [#265](https://github.com/yoichiozaki/chronograph/issues/265) SPARQL 1.1 queries and updates | 2 | 70 | merged (`4697ba5`) |
| [#266](https://github.com/yoichiozaki/chronograph/issues/266) Standing Cypher queries | 2 | 71 | merged (merge of `6026329`, before `d87e8d5`) |
| [#267](https://github.com/yoichiozaki/chronograph/issues/267) Ontology Studio (WebAssembly demo) | 3 | 72 | merged (`a212e04`) |
| [#268](https://github.com/yoichiozaki/chronograph/issues/268) `revert` of merged-in commits (found while building #267) | follow-up | 73 | merged (`0e1614a`) |

Wave 1 evidence on `main` at `b9dd696` (local, Windows, i7-12700K):
- `python scripts\verify.py --profile quick`: PASS 18/18 (`build/evidence/quick-20261222T134307Z`), 728 Rust tests passed, 4 ignored.
- `--profile dist --pythons 3.13`: PASS 24/24 (`build/evidence/dist-20261222T134502Z`), 455 Python tests ran, 1 skipped.

The merges needed three integration fixes:
- the zdiff3 conflict hunks of #260 split a test and a `Mutation(...)` (`a469d54`);
- the TCK ships in the sdist (`6b76dd7`);
- the RDF benchmark test now takes the serial lock (`b9dd696`).

RDF's `Error::WorkLimitExceeded` was folded into Datalog's `Error::LimitExceeded`, both raised in Python as `LimitExceededError`. Mutation controls: 81.

Wave 2 evidence on `main` at `34b49de` (local):
- `python scripts\verify.py --profile quick` on `4697ba5`: PASS 18/18 (`build/evidence/quick-20261222T170910Z`), 854 Rust tests passed, 4 ignored.
- The CI documentation gate (`RUSTDOCFLAGS=-D warnings cargo doc ...` and the doc tests): pass, 63 + 0 + 1 doc tests.
- WebAssembly `node tests/wasm/smoke.mjs`: 26 checks and 8 playground checks passed.
- `--profile dist --pythons 3.13` on `34b49de`: PASS 24/24 (`build/evidence/dist-20261222T172601Z`), 500 Python tests ran, 1 skipped.

Fixes made during the wave 2 merges:
- CI's rustdoc gate denied links written in wave 1 (`c2a3ab3`);
- a #261 test did not compile on the MSRV, Rust 1.88 (`b736248`);
- two docs examples bound the same name (`34b49de`).

Mutation controls: 111.

Release evidence for `main` at `f1b7719` (all of #259–#267, version 0.5.0):
- **CI run 51144576811: 28 of 28 jobs pass.**
  - Three re-runs of the macOS native-checks job were needed, because GitHub's macOS arm64 runners were out of capacity ("not acquired by Runner").
  - The full profile passed 49/49 (`full-20261222T190722Z`): the release suite (854 tests), the property campaign (1,000 + 1,000 histories) and the 111 mutation controls (2,173 s).
  - Line coverage was 94.62% (60,510 of 63,952 lines): the versioned core 93.85% and the algorithm library 96.41%.
  - The full profile's CI limit was raised from 60 to 120 minutes (`dff18f5`). It had taken 52 minutes before 0.5 and timed out after 0.5.
- **Pages run 51144576927** deployed the site. It first ran the new headless browser check of the Ontology Studio on the runner's Chrome.
  - Over HTTPS, every new documentation page returned 200.
  - The live Ontology Studio loaded engine 0.5.0 in 629 ms and computed its figures in the tab: align 41 ms with F1 0.970, reason 196 ms, 6 unsatisfiable classes, 16 SHACL violations.
- **Local checks:**
  - quick: 18/18.
  - dist (3.13): 24/24, 506 Python tests.
  - rustdoc gate: pass.
  - `node tests/wasm/smoke.mjs`: 26 + 8 + 20 checks.
  - `node tests/site/ontology_studio_browser.mjs build/site`: 38 of 38 with Chrome.

#268 is verified locally on `f0aa248`:
- quick: 18/18, 862 Rust tests;
- dist (3.13): 24/24, 507 Python tests;
- rustdoc gate and 64 + 0 + 1 doc tests: pass;
- WebAssembly smoke: 26 + 8 + 20 checks;
- mutation controls: 113 (the #268 agent observed 113/113 caught).

On CI, run 51169996323 on `7f8d96b` passed 28 of 28 jobs; the macOS jobs had to be re-run after capacity cancellations.
- The full profile passed 49/49 (`full-20261222T210724Z`): the release suite (862 tests) and all 113 mutation controls caught (2,521 s).
- Line coverage was 94.63% (60,576 of 64,011 lines).
- Pages run 51169996386 deployed `7f8d96b` after the Studio's browser check.

Issues #257 and #259–#268 and the roadmap #258 are closed with evidence comments, and the `0.5.0` milestone is closed. The documented limits and optimizations are collected in [#269](https://github.com/yoichiozaki/chronograph/issues/269). #3 and #7 remain blocked by the environment, as before.

Each item is built in its own worktree (`..\cg-wt\issue-N`, branch `issue/N-*`) from `main`, then
merged and verified here. Next commands after each merge:

- `python scripts\verify.py --profile quick`
- `python scripts\verify.py --profile dist --pythons 3.13`
- then the full and dist profiles and CI (`gh workflow run CI --ref <integration branch>`) before
  pushing `main`.

## Remaining issues and pull requests (complete, 2026-12-22)

The owner asked to handle the open issues and the incoming pull request. Six issues were
implemented in parallel worktrees, merged into `main` at `58a0011`, verified, and measured before
and after on a quiet machine; two remain blocked by the environment; one follow-up was split off.

| Item | State | Evidence |
|---|---|---|
| PR #256 (external, AI-prepared, not compiled) | CLOSED | Duplicated the fix of #252 already on `main` (`a4eb1e8`, which also bounds live masks); its one new case, an unknown ID failing the whole batch, added to the existing test in `c63fedc` with credit; closed with an explanation |
| #5 near-global shortest-path updates | FIXED | Decision 59: after `max(256, bound/16)` label writes the update continues in the fresh build's loop; work counters unchanged. Official paired B/C (default policy): `chain` global 0.80 → 1.01×, `chain` decrease 0.91 → 1.08×, `grid` global 0.87 → 0.99× (dynamic: 0.80 → 1.01×, 0.91 → 1.09×, 0.85 → 0.99×); three mutation controls |
| #8 adverse analytics-index cells | FIXED | Decision 60: SCC certificates and boundary lists, zero-flow rebuilds reported honestly. Official: SCC `ring` delete 0.63 → 4.33×, `components` insert 0.75 → 77.9×, flow `components` insert 0.92 → 0.99×, `chain` insert 0.65 → 0.95× (every update still rebuilds, after a sixty-fourth of the graph's work); five mutation controls |
| #9 incremental minimum spanning forest | FIXED | Decision 61: `SpanningForest` on persistent parent links (cycle rule, smaller-side cut rule, budgeted rebuilds); Rust tests against Kruskal on a map model and a cycle-property certificate over random branching histories, Python against NetworkX; official 12.8–498× except `chain` (1.45× / 0.63×); two mutation controls |
| #10 incremental dominator trees | FIXED | Decision 62: depth-based search for insertions, local Lengauer–Tarjan for removals (dynamic), O(log depth) dominance; tests against the definition on about 7,200 versions and against `dominator_tree`; official insertions 366–705×, `cfg` 15.2× / 4.42×, shallow-tree deletions and component-waking insertions rebuild (0.80–1.03×); one mutation control |
| #11 chunked persistent storage | FIXED | Decision 63: node-trie leaves of 8 entries, adjacency blocks of 16–64 entries for lists longer than 64. Graph storage per retained branch (exact, `chronograph-bench storage`, before measured by cherry-picking the tool onto `ec08577`): −45.9% to −50.2% (non-hub), −58.7% to −72.1% (hub); retained sibling of C −3.5% to −40.8% (shortest paths), −11.5% to −20.2% (connectivity); base live bytes +0.74% to +1.18%; ingestion median +3.7%; fresh builds +2–5%; core-number updates +6% to +53% (leaf-width experiment: 32-entry leaves restore them, 16-entry leaves keep most of the cost; 8 kept, see decision 63); canonical bytes, digests, commit IDs and index results unchanged (golden test); two mutation controls |
| #12 Resilience Lab extensions | DONE (6 of 7) | Stratified rare-event sampling, annual rates (EAL, return levels), recovery chains (lost pallet-days), exact portfolio search (greedy gap 10.2% at ¥150B), stable minimum cuts, fragments from `Paths.diff`; the page checked in a browser by the implementing session; multicommodity flows split off as #257 (they need an LP) |
| #3 MSVC builds locally | BLOCKED | Build Tools 2026 without the C++ workload and Windows SDK, no administrator rights; the `xwin` route needs the owner to accept Microsoft's license terms. MSVC stays covered by CI. Issue commented and labelled `blocked` |
| #7 full target benchmark profile | BLOCKED | Needs a dedicated host (several hundred hours); hosted runners would confound the paired method ratios. Commented and labelled `blocked` |

Verification of `58a0011` (local unless noted): quick 18/18 `build/evidence/quick-20261222T041818Z/`;
`cargo test --release --locked` 581 passed, 4 ignored (53 suites); rustdoc `-D warnings` and doc
tests (47 + 0 + 1); mutation controls **52/52** caught `build/evidence/mutation-controls-20261222T041818Z/`;
MSRV 1.88.0 build and 141 library tests; Python 398 tests (1 free-threaded-only skip) against a
freshly installed wheel with NetworkX and NumPy required, stubtest, `mypy --strict` (45 files);
the `wasm32` build and its Node.js smoke test (21 + 8 checks); the Pages build steps (site tests,
demo data, Resilience Lab data in 35.6 s, 524 KiB); dist on all seven interpreters **106/106**
`build/evidence/dist-20261222T043223Z/` (398 Python tests each, installed files equal the wheel's).
CI run 50970713799 (`workflow_dispatch` on branch `integration/remaining-issues` = `58a0011`):
**28/28 jobs green** after re-running macOS jobs that no hosted runner picked up (three attempts);
full profile 49/49 with core line coverage **95.45% (34,251/35,882 lines)**, versioned core 94.34%,
algorithm library 96.52%, mutation controls 52/52, property campaign 1,000 + 1,000 histories.

Official benchmarks (`build/bench/official-20261222.log`), all with `--generator gen-v1` (the plans
of the 0.2/0.3 runs), 1 warm-up + 5 repetitions, every result verified, 0 failed processes, back to
back in the order base / 0.4.0 / 0.4.0 dynamic / base dynamic / base indexes / 0.4.0 indexes
(13:45–16:44 JST): `standard-20261222-base`, `standard-20261222`, `standard-20261222-dynamic`,
`standard-20261222-base-dynamic`, `indexes-standard-20261222-base`, `indexes-standard-20261222`;
method A drift 1.00–1.01× (geometric means). Tables in
[docs/performance.md](docs/performance.md#040-runs-after-issues-5-8-and-11) (generated with
`scripts/bench_report.py --update-docs`) and the [index runs](docs/performance.md#040-index-runs).
*Correction:* an unrelated Node.js test process of another project (PID 38052, started 2026-12-20
12:56) kept one hardware thread busy during these runs and during the published 0.2 and 0.3 runs,
whose run-hygiene note said no builds or tests ran; it was not stopped because it is not this
project's. A runaway Python process of this session (started 2026-12-21 07:21, a full core for 27
hours) was stopped before the runs.

Next commands: `python scripts/verify.py --profile quick`; `python scripts/verify.py --profile dist`;
`python scripts/mutation_controls.py`; the 0.4.0 benchmark commands under
[Reproduce](docs/performance.md#reproduce).

## Repository review campaign (complete, 2026-12-22)

The owner asked for an all-round review of the repository by gpt-6.3-astra (1M context, maximum
reasoning effort), its findings filed as GitHub issues and addressed one by one.

| Step | State | Evidence |
|---|---|---|
| Review | DONE | Six independent reviewer sessions on HEAD 948ae35, one area each: core engine 27 issues, incremental indexes 23, algorithm library 75, storage/replication/queries 33, Python bindings and packaging 35, platform (WebAssembly, Playground, GPU, site, benchmarks, verification, CI) 50. Issues #13–#255, label `review`; priority high 84, medium 145, low 14 |
| Fixes | DONE | Eight fixer sessions in separate worktrees (branches `review/<area>`), one commit per issue with `Fixes #N` and, except for documentation, a regression test that fails without it. Every finding was confirmed and fixed in code or documentation; none was rejected. Merges: core f556d74, platform A 61d6205, storage e94a245, Python daa1123, platform B 82b3d69, library A dbb44ec, indexes 923f410, library B 3a5a3a8; conflicts resolved by hand (recorded with `git rerere`), mutation-control anchors re-anchored where fixes moved the code |
| Behaviour changes | DONE | Listed in CHANGELOG 0.4.0 "Changed": `Value` drops iteratively (no moving fields out by pattern, #159), at most 2³² − 2 live nodes (#184), openCypher-conformant query precedence, errors and lazy `LIMIT` (#47, #163, #187), WebAssembly argument names (#44), `PageRankStats.reason` (#38), `RepositoryServer.drain` (#134), stricter library argument validation; GPU PageRank sums in 64-bit fixed point (#88: 2.6–17× on 1,000,000 nodes, the earlier 7.3–26× is *stale*) |
| Integration | DONE | Before pushing each batch: quick profile, mutation controls, the Python suite against a freshly installed wheel (NetworkX and NumPy required), stubtest, `mypy --strict`, acceptance, the `wasm32` build and its Node.js smoke test. CI run 50876725815 (eda39e8) and 50883655826 (4b8a524): 25/25 jobs; core line coverage 94.12% (26,262/27,904) at 4b8a524 |

Found and fixed while integrating (CI run 50889279678 for bb7d62a failed; Pages run 50889279434
too):
- `2f64.powi(-1074)` evaluated to 0.0 on the Linux and macOS runners (Windows-gnu: the smallest
  subnormal), failing a test expectation; the expected value is now `f64::from_bits(1)`.
- Public rustdoc linked private helpers (`Pruner`, `nonnegative_expm`, `grounded_elimination`), an
  error under `RUSTDOCFLAGS=-D warnings` (Pages and the native jobs).
- The verification gate for GPU tests looked for a message the new test harness no longer prints;
  it now requires the harness's no-adapter report and its ignored tests.
- A GIL-release test skips on free-threaded builds; that skip is now allowed exactly there.
- A thread test that gave the other thread three short operations failed once on macOS 3.14t; it
  now repeats the operation for up to 5 s, and a control shows that GIL-holding Python code never
  lets the other thread in.
- *Correction*: since 0.2, CI's "CPython 3.15" wheel legs on Windows, Linux x86-64 and Linux arm64
  ran the free-threaded 3.15.3 that uv had installed for the abi3t build (evidence logs of run
  50851078996: `Using CPython 3.15.3+freethreaded`; macOS used the GIL-enabled framework build).
  GIL-enabled 3.15 was covered on those platforms only by local dist runs. The dist profile now
  requests `3.15+gil` and checks each venv's build.
- *Correction*: uv reused its cached copy of an earlier wheel with the same file name, even for a
  fresh copy in a new directory (observed 2026-12-22: the installed `__main__.py` of a 0.4.0
  abi3t wheel came from a build two hours older, and failed a test the new wheel passes). Local
  dist-profile and FFI results recorded below before this date may therefore describe an earlier
  build of the same version; CI jobs run without a uv cache and are unaffected. Artifacts are now
  installed with `--no-cache` and the installed files are compared with the artifact byte for
  byte.

Local evidence for the final state: quick 18/18 `build/evidence/quick-20261221T210908Z/`; mutation
controls 39/39 caught `build/evidence/mutation-controls-20261221T202427Z/` (anchors re-checked
after the documentation edits); dist on all seven interpreters **106/106**
`build/evidence/dist-20261221T211245Z/` (CPython 3.11–3.15, 3.14t, 3.15t: each venv's build
checked, installed files equal the wheel's, 372 Python tests each with only the allowed skips,
acceptance, examples, stubtest; `mypy --strict`; the sdist built from source, its package files
checked, acceptance; external Cargo consumers); Python suite 372 tests (1 free-threaded-only
skip) on 3.13 with NetworkX 3.7 and NumPy 2.5.5 required; rustdoc `-D warnings` and doc tests;
MSRV 1.88.0 build and 116 library tests; the Pages build steps (site tests 4/4, demo data,
Resilience Lab data, site) run locally.

CI run 50900301334 (4424050): **28/28 jobs green** (four macOS wheel jobs that no hosted runner
picked up, "not acquired by Runner of type hosted even after multiple attempts", were re-run and
passed); full profile 49/49 with core line coverage **95.21% (31,039/32,600 lines)**, versioned
core 93.54%, algorithm library 96.51%, mutation controls 39/39, the property campaign of 1,000 +
1,000 histories and `cargo audit` of all three workspaces; the "CPython 3.15" legs ran the
GIL-enabled 3.15.3 on Linux x86-64, Linux arm64, Windows and macOS (venv build checked, installed
files equal the wheel's, 372 Python tests), the 3.15t legs the free-threaded build. Pages run
50900301225 deployed (the corrected rustdoc pages checked over HTTPS). All 243 review issues are
closed.

Next commands: as for 0.4.0 below, plus `python scripts/verify.py --profile dist` (all seven
interpreters).

## 0.4.0: the former non-goals (complete, 2026-12-21)

The owner asked whether the README's non-goals are technically impossible and, if not, to implement
them. They were scope decisions of the 0.1 mandate ("record as future ideas"), not impossibilities
([decision 42](docs/decisions.md)). 0.4.0 adds them as opt-in features, in dependency order, without
changing the existing contracts (exact `u64` weights, acceptance suite unchanged).

| Track | State | Evidence |
|---|---|---|
| Node and edge attributes (versioned, diffs, merges, histories, format v2, digest, Python, NetworkX) | PASS (local) | commit 06fa6f7; Rust `tests/attributes.rs` 9 tests incl. a 60-round random model check and 20 malformed v2 encodings; Python `test_attributes.py` 22 tests; quick 13/13 `build/evidence/quick-20261221T080347Z/` |
| Float and negative weights (attribute weights in the library) | PASS (local) | 16 functions (Dijkstra family, Bellman–Ford family, negative cycles, Johnson, spanning edges) in `algorithms/real.rs`; Rust `tests/real_weights.rs` (900 random graphs against brute force, exact dyadic costs); Python `test_alg_real.py` against NetworkX 3.7; quick 13/13 `build/evidence/quick-20261221T082322Z/` |
| Commit timestamps, time travel, time windows | PASS (local; time windows with the temporal track) | `Graph::commit_at`, `merge_at`, `Snapshot::{timestamp, parent, ancestor, as_of, timeline}`, format v2 timestamp flag; Rust `tests/time_travel.rs` (every ancestor of 4 random branching histories rebuilt and compared byte for byte; a mutation that skips attribute restoration fails it); Python `test_time_travel.py`; quick 13/13 `build/evidence/quick-20261221T083754Z/` |
| Temporal (time-respecting) paths | PASS (local) | `algorithms/temporal.rs` (earliest arrival and paths, latest departure, fastest, shortest and min-hop journeys after Wu et al. 2014; `time_window`); Rust `tests/temporal.rs` (500 random contact graphs vs enumeration of every journey; a mutation without same-instant settling fails it); Python `test_alg_temporal.py`; mutation controls 24/24 caught `build/evidence/mutation-controls-20261221T085416Z/` |
| Historical corrections (amend, rebase) | PASS (local) | `rebase`, `amend`, `revert` (`rewrite.rs`), `ReplayConflict`; Rust `tests/rewrite.rs` (corrections reach every replayed version of 8 random histories exactly, originals unchanged, conflicts named, timestamp rules); Python `Corrections` tests in `test_time_travel.py` |
| Durable repositories, stable commit IDs | PASS (local) | `repo.rs`: content-addressed `CommitId` over whole histories, `Repository` (immutable verified objects, compare-and-swap refs under lock files, `publish` with replay, serializable `update`, `Graph::head`); Rust `tests/repository.rs` 10 tests (every object of a history damaged 4 ways is detected; 6 threads × 15 publishes and 6 × 12 increments lose nothing); Python `test_repository.py` 19 tests (commit IDs recomputed from the documented format with `hashlib`; forged objects rejected); mutation controls 26/26 caught `build/evidence/mutation-controls-20261221T093610Z/`; quick 13/13 `build/evidence/quick-20261221T093938Z/`; stubtest and `mypy --strict` clean |
| Multi-process transactions, replication | PASS (local) | `Repository.transaction` (context manager), `update` across processes: 4 processes × 6 rounds of an increment and a transaction, exact counter and node count (`test_processes_never_lose_updates`); `push`/`fetch`/`pull`/`clone_to` fast-forward only with `NotFastForwardError`, merge-into-remote and rebase flows tested in Rust and Python |
| Parallel edges | PASS (local) | `multi.rs`: keyed parallel edges stored as records on a projected edge (smallest weight), record-level `apply_diff` (so merges, rebase, amend, revert), format flag bit 3, digest marker, library integration (cheapest real cost, per-parallel-edge contacts, `time_window`); Rust `tests/multigraph.rs` 7 tests (480 committed versions vs a model incl. round trips; 300 random merges vs a per-key three-way model; forged encodings rejected); Python `test_multigraph.py` against NetworkX `MultiGraph`/`MultiDiGraph` (parallel edges, projection, Dijkstra, round trips); mutation controls 28/28 caught `build/evidence/mutation-controls-20261221T100728Z/`; quick 13/13 `build/evidence/quick-20261221T101108Z/`; stubtest and `mypy --strict` clean |
| Graph query language | PASS (local) | `query/` (lexer, recursive-descent parser, backtracking matcher with WHERE pushdown, three-valued logic, aggregation, ordering); Rust `tests/query.rs` 9 tests (edge filters, cycles under relationship uniqueness, variable-length trails, aggregation and multi-clause joins against brute force on 60+ random graphs each; Cypher expression semantics; 10 syntax errors with positions and 13 runtime errors); Python `test_query.py` against NetworkX (filters, degrees, triangles, groups); runnable `docs/query.md`; mutation controls 30/30 caught `build/evidence/mutation-controls-20261221T102701Z/`; quick 13/13 `build/evidence/quick-20261221T103026Z/`; stubtest and `mypy --strict` clean |
| Incremental algorithm library | PASS (local) | `incremental.rs`: `PageRankIndex` (signed residual push with exact residual and lazy rescaling; guaranteed L1 error) and `LocalIndex` (any node-local function with a radius); Rust `tests/incremental.rs` 4 tests (≥1000 incremental updates along random branching histories within tolerance of a converged power iteration; local values equal recomputation for radii 1 and 2; neighborhood-only recomputation); Python `test_incremental.py` against NetworkX's pure-Python PageRank; `pagerank_updates` example measured: 30,000-node random graph, tolerance 1e-4, one node with an arc 2,705 pushes vs 340,484 for the build; mutation controls 32/32 caught `build/evidence/mutation-controls-20261221T105234Z/`; quick 13/13 `build/evidence/quick-20261221T105710Z/`; stubtest and `mypy --strict` clean |
| WebAssembly build and browser GUI | PASS (local) | `crates/chronograph-wasm` (no dependencies, no imports; one JSON protocol over `cg_input`/`cg_call`/`cg_output`; versions, queries, 162 algorithms, 38 generators, incremental indexes, snapshot bytes); 25 native protocol tests + 1 doctest (strict JSON reader, exact tagged values, RFC 4648 vectors, every operation, atomic edit lists, every truncation of a request, all 162 algorithms and 38 generators, results equal to direct core calls); the real module (`--profile wasm`: 2,509,169 bytes, 795,776 gzip -9) under Node.js v26.15.1: `tests/wasm/smoke.mjs` 12/12 (memory growth, single-thread fallback, `BigInt`, `-0`, NaN, tag-like keys); Playground `site/playground/` exercised in the integrated Chromium-based browser over a local server: engine loaded in 195 ms cold, all samples, 6 example queries, algorithms with overlays (shortest path, PageRank, Louvain, maximum flow, `ego_graph`), merges, diff overlay, scrubbing, revert, node and edge histories, the live index (build → rebuild with its reason → incremental), an atomic failed commit and a `2**64 - 1` weight; mutation controls 35/35 caught `build/evidence/mutation-controls-20261221T120537Z/`; quick 13/13 `build/evidence/quick-20261221T122438Z/`; rustdoc `-D warnings` clean |
| GPU | PASS (local; CI job added) | `crates/chronograph-gpu` (separate workspace; wgpu 31.0.1 with Vulkan/DirectX 12/Metal; WGSL kernels for breadth-first levels, frontier Bellman–Ford shortest paths with a checked 32-bit bound, min-label components with pointer jumping, and `f32` PageRank with the CPU's definition); new public `algorithms::compressed_adjacency` (the cached CSR, also what the GPU uploads); `tests/gpu.rs` 6 tests + 2 unit tests + doctest equal to the CPU library on random graphs incl. two-dimensional grids, run with `CHRONOGRAPH_REQUIRE_GPU=1` on an NVIDIA GeForce GTX 1650 through Vulkan (driver 610.88) and DirectX 12; `gpu_bench` (1,000,000 nodes, 5,000,000 arcs vs one core of an i7-12700K): BFS 9.9×, shortest paths 12.4×, weak components 7.3×, PageRank (30 iterations) 26.0× with every result checked (PageRank L1 difference 3.13e-7); 20,000 nodes: 0.69–1.2× (no gain) (*stale*: superseded after the review fixes #88 and #90, which sum PageRank in 64-bit fixed point and check every timed run; re-measured 2026-12-22: 2.6–17× on 1,000,000 nodes, 0.98–2.3× on 20,000, see docs/performance.md); three deliberate shader defects (largest instead of smallest label, PageRank without the dangling mass, a frontier that never grows) each failed the GPU tests locally; lockfile audit: 110 packages, all permissive licenses, recent releases pinned back to ≥7-day-old ones (smallvec 1.16.6, libc 0.2.191, tokio 1.54.2); quick 16/16 `build/evidence/quick-20261221T132758Z/` |
| Replication between machines over HTTP | PASS (local) | `remote.rs`: `RepositoryServer` and `RemoteRepository` on `std` only (HTTP/1.1 subset; bearer token checked before any body; bounded connections, header size and time, lists and uploads; `Expect: 100-continue`; busy retries); the sealed `Remote` trait gives local and remote repositories one transfer algorithm (history pages of 16 to 4096 IDs, batches of up to 4096 objects or 64 MiB; every object checked against its ID and the listed history; fast-forward under the ref lock, re-checked when a race moves the ref); Python `Repository.serve`, `RemoteRepository`, `RepositoryServer`, `Repository.clone_from`, `python -m chronograph serve`. Rust `tests/remote.rs` 14 tests + 1 measurement (round trips, divergence and merge, tokens, 4 threads × 5 pushes, 16 rounds × 8 simultaneous pushes with exactly one winner each, objects above 1 MiB, a full server answering `503 Busy` with a waiting client retrying through, malformed/oversized/unauthenticated/hostile raw requests, a server lying about a history, scripted servers for early answers, ignored `Expect`, `503 Busy` and dropped connections), 3 unit tests, a doctest; Python `RemoteReplication` 4 tests (round trip, validation, the command-line server, 3 processes × 5 pushes); IPv6 loopback checked by hand. Found and fixed during the track: a push racing another writer could fail with `RefConflict` (now `NotFastForward` after a re-check; the 3-process Python test exposed it, the 16-round Rust test now catches the mutant 5/5), a server that read bodies before checking the token, connection resets on Windows after early replies (lingering close), connections reset by a busy refusal under parallel load (`os error 10053` in 2 of 3 full runs; clients now retry connections that break before a complete response, safe because every request is idempotent: 5/5 full runs pass), and a protocol with a request per commit (each connection costs 1–4 ms here: 12.0 s against 3.1 s between directories for 1,000 commits; batched: 1.32–1.34 s against 1.35–1.41 s; one new commit 5.9–11.6 ms push, 6 ms pull; nothing new 2 ms). Mutation controls 39/39 `build/evidence/mutation-controls-20261221T161427Z/` (and `...T150944Z/` before the retry change); quick 16/16 `build/evidence/quick-20261221T161427Z/`; Python 303 tests (2 skips), stubtest and `mypy --strict` clean; rustdoc `-D warnings` clean; `wasm32` builds |

CI run 50834735591 (26b98d7): **25/25 jobs green** (one macOS job that no hosted runner picked up, "not acquired by Runner of type hosted even after multiple attempts", was re-run and passed); full profile 45/45 with core line coverage **93.83% (25,828/27,527 lines)**, `remote.rs` 83.45%, `repo.rs` 90.83%; Pages run 50834735588 deployed (the replication sections of the semantics, format and performance pages and the `RemoteRepository` rustdoc checked over HTTPS). The follow-up commit 1a7f630 (the full-server test and the retry of broken connections it motivated): CI run 50844464433 **25/25 jobs green** (again one macOS job without a hosted runner, re-run and passed), core line coverage **93.93% (25,871/27,542)**, `remote.rs` 86.4% (864/1,000); Pages run 50844464559 deployed.

Next commands: `python scripts/verify.py --profile quick`; Python tests with
`python -I -m unittest discover -s tests/python -t tests/python` against an installed wheel;
`cargo build --locked --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm` then
`node tests/wasm/smoke.mjs`; `python scripts/mutation_controls.py`;
`CHRONOGRAPH_REQUIRE_GPU=1 cargo test --locked --manifest-path crates/chronograph-gpu/Cargo.toml --target-dir target`
and `cargo run --release --locked --manifest-path crates/chronograph-gpu/Cargo.toml --target-dir target --example gpu_bench`;
`cargo test --release --locked -p chronograph-core --test remote -- --ignored --nocapture`
(replication throughput).

## Algorithm library (2026-12-21)

The owner asked for the static graph algorithms of nimnet (a NetworkX-inspired Nim library) as a
standard library. 0.3.0 now ships `chronograph.algorithms` (317 public names; Rust
`chronograph_core::algorithms`, 42 source files, about 18,200 lines) and `chronograph.generators`
(40 names), on a cached compressed adjacency view of each snapshot. [docs/library.md](docs/library.md)
lists every function with its method and cost, the conventions, and every deliberate difference
from NetworkX; decisions 38–41 record the design.

| Track | State | Evidence |
|---|---|---|
| Catalogue: traversal, paths, distances, components, centrality, clustering, link prediction, DAGs, cycles, trees and decompositions, matchings, cliques, coloring, cohesion, flows and cuts, communities, isomorphism and hashing, spectral, social, classification, walks, planarity, layouts, operators, generators | PASS | docs/library.md; `test_docs` fails if a public name is missing from it |
| Oracles: NetworkX's pure-Python implementations, brute force, exact linear algebra, error bounds | PASS | `tests/python/test_alg_*.py`; exact equality where NetworkX is deterministic (WL hashes, planar embeddings and Kuratowski subgraphs, Kernighan–Lin, label propagation, triadic census, PageRank, greedy modularity partitions, generators) |
| Determinism and threads | PASS | ties by ID, explicit seeds; `CHRONOGRAPH_NUM_THREADS` caps the parallel centralities, and 1, 3 or the default thread cap give bit-identical results (`test_parallel_searches_match_networkx_and_any_thread_count`, multi-threaded path) |
| Performance against NetworkX 3.7 | PASS | run `library-standard-20261221` (commit 277e3c5): 22 functions, same results, 3.1–152× faster ([performance](docs/performance.md#algorithm-library-against-networkx-03)) |
| Local quick / dist profiles | PASS | quick 13/13 `build/evidence/quick-20261221T063623Z/`; dist **91/91** `build/evidence/dist-20261221T063715Z/` (7 interpreters × 228 Python tests, acceptance 8/8, stubtest, `mypy --strict`, sdist, Cargo consumers) |
| MSRV 1.88 | PASS | local `cargo +1.88.0-x86_64-pc-windows-gnu build -p chronograph-core` and its 42 unit tests; CI job `MSRV (Rust 1.88, chronograph-core)` |
| Line coverage of the core, now including the library | PASS | CI full profile: **96.24% (19,686/20,455 lines)** — versioned core 96.88% (6,713/6,929), algorithm library 95.91% (12,973/13,526) — from Rust tests, the external consumer and the Python suite (228 tests) on an instrumented extension |
| CI and Pages | PASS | CI run 50745366314 (32e1fb0): **23/23 jobs green**; full profile 42/42; Pages run 50745366334 deployed the library page, the benchmark section and the rustdoc of `chronograph_core::algorithms` (checked over HTTPS) |

- Tests: Python 228 (227 run on GIL builds, 1 free-threaded-only skip); Rust `cargo test --locked`
  0 failures (unit, integration and 32 doc tests); clippy `-D warnings` on the workspace, rustfmt,
  ruff, `mypy --strict` (examples, tests), stubtest, rustdoc `-D warnings`.
- Commits: 045704a (catalogue A–E), b90cd2e (catalogue F), 36755a0 (planarity, layouts), 124beac
  (docs), 1445a2b (performance, greedy modularity parity, thread cap), a851e18 (cliques), 277e3c5
  (benchmark reports), 39310f6 (coverage with the Python suite, benchmark docs), 32e1fb0 (ledger).
- Findings from the benchmark and the extra verification, all fixed and covered by tests:
  1. `greedy_modularity_communities` differed from NetworkX on a 1,000-node graph (modularity
     0.3264 against 0.3278): the gains were computed with different floating-point operations,
     and `best_n` stopped merging instead of forcing merges. It now repeats NetworkX's arithmetic
     and tie-breaking merge for merge, adds `cutoff`, and unites the largest communities when no
     pair is adjacent; partitions are equal on graphs of up to 600 nodes in the tests and 1,000 in
     the benchmark.
  2. Louvain and the label propagation variants looked neighbor communities up by linear search
     (quadratic at hubs): Louvain 952 → 348 ms and semi-synchronous label propagation 46.6 →
     15.7 ms on 20,000 nodes (development runs). A differential check of 334 results (seeded
     Louvain and label propagation, WL hashes, triangles, clustering) against the previous build
     found them identical except weighted clustering.
  3. Triangle counts and clustering used `O(Σ d²)` neighbor scans (now the forward algorithm),
     Weisfeiler–Lehman hashing allocated per neighbor and per hex digit, and maximal cliques merged
     long sorted lists; weighted clustering moved by at most 5.6e-17 (summation order).
  4. With Python 3.11 the newest NetworkX is 3.6.1, whose `leiden_communities` only dispatches to
     backends: the comparison test now falls back to Louvain there (it failed in the first dist run).
- CI run 50745366314 (32e1fb0): every wheel leg (Linux x86-64 and arm64, macOS, Windows; CPython
  3.11–3.15, 3.14t, 3.15t) ran the 228 Python tests against its installed wheel; the full profile
  passed 42/42 (release-mode tests 218 passed in 26 suites, 32 doc tests, mutation controls, the
  property campaign, `cargo audit` on both lockfiles, license inventory) with the coverage above.
- Readiness: **RELEASE_CANDIDATE_VERIFIED** for 0.3.0 at 32e1fb0 (supersedes e6798d9 below): every
  mandatory gate passes with observed local and CI evidence. Not released: publication is not
  authorized (`docs/release-checklist.md`).

Next commands: `python scripts/verify.py --profile full` (on Linux, macOS or Windows/MSVC for
coverage; CI job `full profile`);
`python scripts/bench_library.py --profile standard` (needs `networkx` and `scipy` next to the
wheel); `python -m unittest discover -s tests/python -t tests/python` from an environment with the
wheel and `requirements-test.txt`.

## License and registry names (2026-12-21)

The owner delegated the two open owner decisions (issues #1 and #2) on 2026-12-21. Decisions 36
and 37 in [docs/decisions.md](docs/decisions.md) record the reasoning.

| Track | State | Evidence |
|---|---|---|
| License: **MIT OR Apache-2.0** | PASS | `LICENSE-MIT` (SPDX text), `LICENSE-APACHE` (ASF text, SHA-256 `cfc7749b…3d30`); `license` in the workspace and every crate manifest; PEP 639 `license` and `license-files` in `pyproject.toml` |
| Wheel and sdist metadata | PASS | maturin 1.16.0 writes Metadata 2.4 with `License-Expression: MIT OR Apache-2.0` and `LICENSE-MIT`, `LICENSE-APACHE`, `THIRD-PARTY-NOTICES.txt` under `.dist-info/licenses/`; the sdist carries the three files; the dist profile now checks both |
| Third-party notices for the compiled extension | PASS | `THIRD-PARTY-NOTICES.txt` from `scripts/third_party_notices.py` (Cargo.lock: Rust standard library, `libc`, `once_cell`, `portable-atomic`, `pyo3`, `pyo3-ffi`, all MIT OR Apache-2.0, redistributed under MIT); the quick profile fails when it is stale |
| Registry names | PASS | PyPI `chronograph-vg` and crates.io `chronograph-core` were free on 2026-12-21 (registry APIs: 404); import name `chronograph` unchanged (acceptance contract); the clash with the PyPI stopwatch `chronograph` (same top-level module) is documented in the README and FAQ |
| Publication | NOT DONE | not authorized; `publish = false` stays on every crate; `docs/release-checklist.md` item 1 lists the steps (re-check names, enable `publish` for `chronograph-core` only, license files in the crate package) |
| CI evidence | PASS | run 50704901526 (e6798d9): 23/23 jobs, details below |

- Local quick profile: **13/13 PASS**, `build/evidence/quick-20261221T005924Z/` (adds "license
  metadata" and "third-party notices match Cargo.lock"). Negative controls: appending a line to
  `THIRD-PARTY-NOTICES.txt` makes `--check` exit 1, and removing `license.workspace` from one crate
  makes the metadata check report it.
- Local dist profile: **91/91 PASS**, `build/evidence/dist-20261221T010010Z/` — the wheel checks of
  the three families (`cp311-abi3`, `cp315-abi3.abi3t`, `cp314-cp314t`) now require
  `License-Expression: MIT OR Apache-2.0` and the three license files, the sdist check the same
  files; installed tests, stubtest and `mypy --strict` unchanged and green on 7 interpreters.
- CI run 50704901526 (e6798d9): **all 23 jobs green**. The native checks ran the new quick steps
  (ubuntu: quick 15/15, including the license metadata and the notices check), every wheel leg's
  dist profile checked the wheel and sdist license metadata and files (for example ubuntu ×
  CPython 3.13: dist 23/23), and the full profile passed 34/34: core line coverage **96.23%**
  (6,660/6,921 lines), mutation controls, the property campaign with the same counts as before,
  `cargo audit` on both lockfiles, license inventory (29 third-party crates, none flagged). Pages
  run 50704901433 deployed the site with the license in the footer; issues #1 and #2 are closed
  with comments that record the decisions.

Readiness (*stale*: superseded at 32e1fb0, section above): **RELEASE_CANDIDATE_VERIFIED** for 0.3.0 at e6798d9. Every mandatory gate (G0–G8 and
the 0.2 and 0.3 tracks below) passes with observed local and CI evidence, and the two owner
decisions that withheld the label until now are made. It is **not released**: publication is not
authorized, and the remaining steps (re-check the names, tag, date the changelog, upload) are in
`docs/release-checklist.md`. Limitations that remain: no local MSVC build (#3; CI covers MSVC),
adverse benchmark cases (#5, #8), and the optional target benchmark profile, BLOCKED locally (#7).

## Showcase application: Resilience Lab (2026-12-21)

The owner asked for an ambitious application built on Chronograph, implemented as a demo. The
Resilience Lab ([docs/resilience-lab.md](docs/resilience-lab.md)) assesses a synthetic national
supply network against 2,000 simulated hazards (one branch per evaluation), replays two years of
quarterly changes as commits, and plans investments with three-way merges; an interactive page
replays any event. It uses only the public Python API of 0.3.0; no library code changed.

| Track | State | Evidence |
|---|---|---|
| Design: two layers in lockstep (directed capacity / undirected time), hazards with common random numbers, greedy portfolio by merges | PASS | docs/resilience-lab.md |
| Implementation: `examples/resilience_lab` (8 modules, about 1,800 lines), `scripts/resilience_data.py` | PASS | ruff, `mypy --strict` (examples and tests) |
| Correctness: incremental evaluation equals recomputation | PASS | reference run 360/360 recomputations equal (the run aborts on a mismatch); the test run recomputes every evaluation |
| Tests | PASS | `tests/python/test_resilience_lab.py` 8 tests in about 4 s; the page's Python example runs in `test_docs.py`; local dist profile 91/91 with 91 Python tests per interpreter |
| Interactive page `site/demo/resilience/` | PASS | local browser checks of all five tabs, event replay and zoom, history and plan maps, light and dark themes, 390 px width, no console errors; the deployed page rechecked over HTTPS |
| Pages build and deployment | PASS | Pages run 50701762061 (5e1ed1b) generated the data on Linux (60.18 s) and deployed it; the live page, data and docs page return 200 and render without console errors |

- Reference run (Windows 11, i7-12700K, CPython 3.13.17, chronograph 0.3.0;
  `python scripts/resilience_data.py`): 55.0 s for the whole pipeline, 34,000 event evaluations,
  68,837 snapshots, 52 merges and 2 conflicts, 403 digest-cache hits. Median per evaluation on the
  360 paired recomputations: 1,007.5 µs incremental against 3,217.2 µs from scratch (3.19×); max
  flow 915.8 against 2,723.8 µs, shortest paths 16.0 against 105.1, connectivity 16.2 against 23.3,
  KPI update from `Paths.diff` 30.9 against 367.4 (full scan). Connectivity rebuilt in 32% of the
  updates (disconnecting removals, as documented for its dynamic policy).
- Findings that changed the model during development, each now guarded by a test or documented:
  1. With an undirected capacity layer the single-commodity flow routed Kyushu freight *through*
     Okinawa to Tokyo in Tokyo earthquakes: Kagoshima–Okinawa was the "most critical lane" for the
     wrong reason and the Okinawa stock point's value was inflated by stock leaking to Tokyo.
     Fixed with a directed capacity layer and receive-only Okinawa lanes
     (`test_okinawa_only_receives`).
  2. Kyushu produced as much as it consumed, so the Kanmon and Kyushu ferry projects had no value;
     production now sits mostly on Honshu, and the ferry retirement and the Kumamoto plant move the
     risk visibly (+32%, then −41%).
  3. Magnitudes were unbounded per region (an "M9.0 Tokyo inland" earthquake); each source region
     now has a maximum magnitude and a truncated exponential distribution without a pile-up at the
     cap (`test_earthquake_magnitudes_respect_their_region`).
  4. Doubling the Tokyo–Okinawa route could never help (it fails outright or has spare capacity);
     the project now adds a second vessel on the Kagoshima–Naha route, the real bottleneck.
- Five projects show no gain at all on the 400 planning events and one almost none; the page and
  the docs report this as a finding rather than tuning it away.
- Local quick profile: 11/11 PASS, `build/evidence/quick-20261221T002754Z/`.
- Local dist profile: **91/91 PASS**, `build/evidence/dist-20261221T003044Z/` — fresh venvs for
  CPython 3.11, 3.12, 3.13, 3.14, 3.15, 3.14t and 3.15t from the built wheels: 91 Python tests each
  (83 before, plus the 8 lab tests), acceptance 8/8, stubtest, examples, `mypy --strict` over
  `examples` (the lab included) and `tests/python`; sdist; external Cargo consumers.
- CI run 50701762091 (5e1ed1b): **all 23 jobs green**; the wheel legs ran 91 Python tests each
  against the installed wheel (for example ubuntu × CPython 3.11: 91 ran, 1 skipped, the
  free-threaded-only test).
- Cross-platform determinism: the site build (Linux x86-64, CPython 3.13.18) produced the same
  report as the local Windows run in every figure except the timings — all 2,000 event rows,
  quarterly risks, criticality and the portfolio. Its engine timings: 1,014.1 µs incremental
  against 3,725.6 µs from scratch per paired evaluation (3.67×).
- Open follow-ups: issue #12 (rare-event sampling, annual frequencies, recovery over time,
  portfolio search, multiple commodities).

Next commands: `python scripts/resilience_data.py` then `python scripts/build_site.py` (site, the
latter with the `markdown` package from requirements-dev.txt);
`PYTHONPATH=examples python -m resilience_lab --help` for the command line.

## Current state: 0.3.0 (2026-12-21)

The owner asked to survey recent graph research broadly and thoroughly and to incorporate what
can be incorporated. 0.3.0 adds the features selected in [docs/research.md](docs/research.md)
(47 references checked against their arXiv or publisher pages, with adopted, deferred and rejected
tables). It is **verified but not released**: publishing is not authorized. The license
(MIT OR Apache-2.0) and the registry names were decided on 2026-12-21 (section above).

| Track | State | Evidence |
|---|---|---|
| Research survey and selection criteria | PASS | docs/research.md; decisions 30–35 |
| Strong components index (ordered searches, dynamic removals, budgets) | PASS | 8a17e68; `tests/strong_components.rs` vs mutual reachability; label-interval invariant test; campaign 19,891 incremental updates; mutants 12–13 |
| Core numbers (order-based k-order of Zhang et al.) | PASS | 8a17e68; k-order invariant test after every step; `tests/triangles_cores.rs`; campaign 20,276; mutant 15; replaced a traversal version that rebuilt at about 12× a fresh build |
| Triangles, clustering, transitivity | PASS | 8a17e68; campaign 20,276; mutant 14 |
| Max flow and minimal minimum cut (warm start, cut reuse, repairs) | PASS | 8a17e68; Edmonds–Karp oracle; feasibility/maximality invariant test; campaign 32,197; mutants 16–17; two review findings fixed with regression tests |
| Bridges, articulation points, dominators, PageRank, CDLP | PASS | 8a17e68; definition oracles, NetworkX, content-independence tests |
| Change-set algebra, content diffs, SHA-256 digests, histories | PASS | 8a17e68; FIPS 180-4 vectors, `hashlib`; mutants 18–19 |
| Python API and stubs | PASS | 961534a; 83 Python tests on 7 interpreters; `mypy.stubtest`; `mypy --strict` |
| Benchmarks of the new indexes | PASS | d846d38; `indexes-standard-20261221`, `indexes-standard-flow-20261221b`: 180 processes, 36,000 verified scenarios, 0 failures; four adverse cells documented (issue #8) |
| Documentation | PASS | 091dd82; research survey, API, semantics, algorithms, format, recipes (executed), performance |
| Release | NOT CLAIMED | publishing is not authorized; license and names decided (decisions 36, 37) |

Readiness: **RELEASE_CANDIDATE_VERIFIED** at e6798d9 (CI run 50704901526); see the license section
at the top.

Next command when publication is authorized: follow `docs/release-checklist.md`.
Open issues: #3 local MSVC verification, #5 SSSP adverse cases, #7 full target profile (BLOCKED
locally), #8 adverse cases of the 0.3 indexes, #9 incremental MSF, #10 incremental dominators, #11
chunked persistent adjacency, #12 Resilience Lab extensions.

### 0.3 evidence
- Commits on `main`: 8a17e68 (core), 961534a (Python), d846d38 (benchmark), a302f05 (verification
  tooling), 091dd82 (docs, version 0.3.0) and this ledger update.
- CI run 50692973766 (091dd82, all 0.3 code and docs): **all 23 jobs green** — native checks on
  ubuntu/windows (MSVC)/macos, MSRV 1.88.0, 18 wheel legs (ubuntu and windows × CPython 3.11–3.15,
  3.14t, 3.15t; macos × 3.11, 3.15, 3.15t; ubuntu-24.04-arm × 3.15) and the full profile on Linux:
  **32/32 PASS**, property campaign with the same counts as locally, mutation controls 19/19, FFI
  pass, smoke benchmark, `cargo audit`, license inventory, line coverage **96.23% (6,660/6,921 core
  lines)** (artifact `evidence-full-ubuntu-latest`). Pages run 50692973694 deployed the 0.3 site;
  `docs/research.html`, the `analytics-indexes-03` section of `docs/performance.html` and the 0.3
  status line were checked over HTTPS.
- Local quick profile (Windows, windows-gnu): 11/11 PASS, `build/evidence/quick-20261220T230234Z/` —
  212 native tests in 26 suites (2 ignored stress entry points), rustfmt, clippy `-D warnings`,
  example, ruff, documentation links, acceptance oracle.
- Local full profile: 27 PASS + line coverage UNAVAILABLE (no profiler runtime on windows-gnu; CI
  measures it), `build/evidence/full-20261220T230305Z/` — release tests incl. stress, rustdoc,
  31 doc tests, property campaign (seed 20261220: 2,000 histories, 40,182 commits, 35,720 dynamic
  repairs, 19,891 strong-component, 20,276 triangle, 20,276 core-number and 32,197 max-flow updates,
  30,688 merges, 7,456 conflicts, no discrepancy), mutation controls 19/19
  (`build/evidence/mutation-controls-20261220T230434Z/`), FFI pass, smoke benchmark, `cargo audit`,
  license inventory.
- Local dist profile: **91/91 PASS**, `build/evidence/dist-20261220T230643Z/` — wheel families
  `cp311-abi3`, `cp314-cp314t`, `cp315-abi3.abi3t` installed in fresh venvs for CPython 3.11, 3.12,
  3.13, 3.14, 3.15, 3.14t and 3.15t: acceptance 8/8, Python suite 83 tests, stubtest, examples;
  `mypy --strict`; sdist; external Cargo consumer.
- Benchmarks (Windows 11, i7-12700K, windows-gnu; `build/bench/`): standard profile, 30-edit
  branches, B = fresh build, C = `at()` with the dynamic policy, every C result compared with B:
  triangles 177–957×, core numbers 17.6–88.8×, max-flow insertions 5,362–38,578× (cut reuse,
  9–19 µs), strong-component insertions 482–713× on three workloads and deletions 2.4–850× on four;
  adverse: strong components 0.64× (`ring` delete), 0.66× (`chain` insert), 0.77× (`components`
  insert), max flow 0.89× (`components` insert). Full tables: `docs/performance.md`.
- Review: an independent code review of the 0.3 diff found no incorrect results (it reported about
  180,000 randomized updates checked against NetworkX and fresh builds) and two flow issues: repair
  searches over cached adjacency lists were not charged to the budget (quadratic rerouting work),
  and stats depended on hash order. Both are fixed with tests that fail without the fixes, and the
  flow benchmark was rerun on the fixed code.
- Benchmark findings that changed the design: on the smoke profile, traversal core maintenance
  rebuilt every insertion at about 12× a fresh build (replaced by the k-order), unbudgeted SCC
  insertion searches cost up to 3.6× a fresh build (budget added) and flow insertions gained only
  about 2× (cut reuse added: 208–357× on four smoke workloads); on the standard profile, flow
  insertions connecting disconnected terminals measured 0.60× while Dinic phases were budgeted
  (now 0.89×).

### Platform matrix (0.3)
Unchanged from the 0.2 matrix below; CI run 50692973766 covered every CI row and the local
profiles covered the Windows windows-gnu row (coverage UNAVAILABLE locally, 96.23% on CI).

### Remaining risks (0.3)
- Not published, and registry names are not reserved until the first upload (decision 37; the
  release checklist checks them again). The PyPI stopwatch package `chronograph` provides the same
  top-level module, so the two cannot share an environment.
- Four measured cells where an incremental update is slower than a fresh build (issue #8): strong
  components when insertions close cycles through much of the graph (0.66–0.77×) or a deletion
  cuts a ring (0.64×), and max-flow insertions that connect previously disconnected terminals
  (0.89×). Results are exact in every case; only time is lost.
- Deferred research items: certificate-based decremental SCC (#8), incremental minimum spanning
  forest (#9), incremental dominators (#10), chunked persistent adjacency (#11).
- The 0.3 benchmark numbers come from one Windows workstation with the gnu toolchain (issue #7).
- Every 0.2 risk below still applies.

## 0.2 delivery (2026-12-21)

The owner asked for commercial-grade quality, every reasonably expected feature, and thorough tests
and documentation. 0.2.0 is **verified but not released**: there is no license (issue #1) and no
public package name (issue #2), so nobody, commercial users included, may use or redistribute it yet.
(*Stale* since 2026-12-21: the license and the names were decided; see the top of this ledger.)

| Track | State | Evidence |
|---|---|---|
| Update policies: dynamic SSSP repair and dynamic connectivity (opt-in; default stays conservative) | PASS | 3dae79b; oracle tests; campaign (35,654 dynamic incremental updates); mutants 6, 7, 9; benchmarks below; issue #4 closed |
| Reverse SSSP, weak connectivity, index exports, dense working labels | PASS | 3dae79b; Rust and Python tests; campaign; mutant 8 |
| Structure algorithms (SCC, topological sort, minimum spanning forest), lineage queries | PASS | 4c60561; oracle tests |
| Persistence: format v1, `to_bytes`/`from_bytes`, pickle, atomic `save`/`load` | PASS | 4c60561; frozen-bytes test; truncation, bit-flip, crafted and random-input tests |
| Batch edits, faster ingestion | PASS | 7546a07, 9e836a3; ingestion 1.8–2.0× faster (standard), 6.0 → 2.8–3.0 s (1M nodes); issue #6 closed |
| Three-way merges and change sets | PASS | a0b9ca5; 8 Rust + 7 Python tests (800 / 600 random merges vs a model); mutants 10, 11; campaign 30,842 merges, 7,514 conflicts |
| Python API: exception hierarchy, interop, protocols, precise stubs | PASS | 2d578cb; `mypy.stubtest`; `mypy --strict` |
| CPython 3.14 / 3.15 and free-threaded 3.14t / 3.15t (no GIL) | PASS | 9714b94; thread tests; local dist on 7 interpreters; 18 CI wheel legs |
| Verification depth: campaign, mutation controls, coverage, docs examples and links | PASS | local + CI evidence below; coverage 96.47% |
| Benchmarks on 0.2 (standard × 2 policies, reduced target, smoke, Python end to end) | PASS | all predeclared tests PASS, 0 mismatches, 0 process failures |
| Documentation and repository hygiene | PASS | f435e5f, f3af638, 854b83e, 530cbed, 66d142b; Pages |
| Release | NOT CLAIMED | license (#1) and public name (#2) are owner decisions |

Readiness: **RELEASE_CANDIDATE_VERIFIED is not claimed** — every verification step passes with observed
local and CI evidence, but a release needs a license and a public name.

Next command (after the owner decisions): follow `docs/release-checklist.md`.
Open issues: #1 license, #2 names, #3 local MSVC verification, #5 adverse cases when one edit improves
almost every distance, #7 full target profile (BLOCKED locally: several hundred hours of runtime).
Local limitations: MSVC C++ build tools absent (administrator rights needed), so local builds use the
user-level windows-gnu toolchain, which has no profiler runtime; line coverage therefore comes from CI.

### 0.2 evidence
- Commits on `main`: 3dae79b, 4c60561, 9e836a3, 7546a07, 2d578cb, a0b9ca5, 0ecd89c, 9714b94, f435e5f,
  f3af638, 854b83e, 530cbed, 7bfea21, 66d142b (benchmarks and docs) and this ledger update.
- CI run 50658584318 (7bfea21, the 0.2 library code): **all 23 jobs green** — native checks on
  ubuntu/windows (MSVC)/macos, MSRV 1.88.0, 18 wheel legs (ubuntu and windows × CPython 3.11–3.15,
  3.14t, 3.15t; macos × 3.11, 3.15, 3.15t; ubuntu-24.04-arm × 3.15) and the full profile on Linux:
  property campaign, mutation controls 11/11, FFI pass, smoke benchmark, `cargo audit`, license
  inventory, line coverage **96.47% (3,631/3,764 core lines)**. CI run 50671897918 (66d142b, benchmark
  docs and tooling on the same library code): all 23 jobs green again, full profile 32/32 PASS, the
  same 96.47%. Pages run 50671897858 deployed the 0.2 docs, demo data (`source_commit` 66d142b) and
  rustdoc; checked over HTTPS.
- Local quick profile (Windows, windows-gnu): 11/11 PASS, `build/evidence/quick-20261220T194802Z/` —
  fmt, clippy `-D warnings` (both workspaces), 143 native tests in 20 suites (2 ignored: stress child
  entry points), benchmark-harness tests, Tokyo example, ruff, documentation links, acceptance oracle.
- Local dist profile on clean HEAD 66d142b: **91/91 PASS**, `build/evidence/dist-20261220T195013Z/` —
  wheel families `cp311-abi3`, `cp314-cp314t` and `cp315-abi3.abi3t`; fresh venvs under a path with
  spaces for CPython 3.11.18, 3.12.16, 3.13.17, 3.14.11, 3.15.3, 3.14.11t and 3.15.3t: provenance,
  acceptance 8/8 (`-I`, outside the checkout), Python suite 71 tests (the free-threading-only test is
  skipped on GIL builds), `mypy.stubtest`, examples; `mypy --strict`; sdist install + acceptance;
  external Cargo consumer; README Rust example.
- Property campaign, full run with seed 20261221 (release build, Windows): 2,000 histories, 40,192
  commits, 35,654 dynamic incremental updates (225 dynamic rebuilds), 30,842 merges and 7,514
  conflicts, all equal to the model oracles (`docs/verification.md`).
- Mutation controls, `build/evidence/mutation-controls-20261220T165943Z/`: baseline passes, all 11
  mutants caught by their named tests; the campaign detects mutant 2 and writes a minimized report;
  both promoted reductions fail on it.
- Benchmarks (Windows 11, i7-12700K, windows-gnu; raw data under `build/bench/`):
  `standard-20261221` (default policy, 360 processes, 11/11 predeclared tests PASS),
  `standard-20261221-dynamic` (180 processes, 6/6 PASS), `target-20261221` (reduced, 24 processes,
  3/3 PASS), `smoke-20261221` (11/11 PASS), `python-smoke-20261221`, `python-standard-20261221`,
  `python-standard-20261221-dynamic`. Highlights: local edits 11.7–220× faster than a fresh index;
  with the dynamic policy deletions 9.4–69× on four of five workloads; adverse cases 0.81–0.91×
  (default) and 0.88× (dynamic, `chain` delete); ingestion 1.8–2.0× faster than 0.1. A dense-switch
  threshold sweep kept the 0.1-era constant (decision 19). Full tables: `docs/performance.md`.
- Issues: #4 and #6 closed with before/after evidence; #5, #7, #3 and #1 updated.

### Platform matrix (0.2)
| Platform | Scope | Status |
|---|---|---|
| Windows 11 x86-64, Rust `x86_64-pc-windows-gnu` + MinGW binutils, CPython 3.11–3.15, 3.14t, 3.15t | build, native tests, property campaign, mutation controls, wheels + sdist installed tests, benchmarks | VERIFIED_LOCAL (coverage UNAVAILABLE locally) |
| Windows x86-64, MSVC (`windows-latest`), CPython 3.11–3.15, 3.14t, 3.15t | native checks, wheel + installed tests | CI only (issue #3) |
| Linux x86-64 (`ubuntu-latest`), CPython 3.11–3.15, 3.14t, 3.15t | native checks, full profile (coverage, campaign, mutation controls, advisories), wheel + installed tests | CI only |
| Linux arm64 (`ubuntu-24.04-arm`), CPython 3.15 | wheel + installed tests | CI only |
| macOS arm64 (`macos-latest`), CPython 3.11, 3.15, 3.15t | native checks, wheel + installed tests | CI only |
| MSRV Rust 1.88.0 (Linux) | `chronograph-core` build + lib tests | CI only |
| PyPy, CPython ≤ 3.10, 32-bit targets, other operating systems | — | not supported / not tested |

### Remaining risks (0.2)
- No license and no public name: the code cannot be used commercially or published (issues #1, #2).
- When one edit improves almost every distance, the incremental update is up to 1.23× slower than a
  fresh build; under the dynamic policy a deletion that detaches most of the graph costs 12% more
  than a rebuild (issue #5; measured and documented).
- One directed version needs 1.9–2.0× the live heap of adjacency arrays, ingestion is 8–12× slower
  (16–17× at 1M nodes) and a fresh Dijkstra about 1.5× slower; the persistent structure pays off from
  the first retained branch and after 5–11 what-if scenarios. (*stale*: review issue #182 found that the stored measurements do not show where the memory premium is recovered; finding 4 of docs/performance.md now says so)
- All benchmark numbers come from one Windows workstation with the gnu toolchain (issue #7).
- Free-threaded builds: calls on one `Graph` are serialized by a lock (no parallel speedup on a single
  workspace; snapshots and indexes are immutable and shared freely). The `cp315-abi3.abi3t` wheel needs
  installers that understand abi3t tags (pip ≥ 26.1).
- Wheel builds are not bit-for-bit reproducible on the local gnu toolchain (observed in 0.1).
- Interned IDs of dropped branches stay in the lineage until it is dropped (no compaction;
  serializing and loading a snapshot starts a compact lineage).

## 0.1 delivery (2026-12-20)

The G0–G8 gates of the original delivery. Their platform matrix and risk list are kept below as
*stale* where 0.2 superseded them.

| Gate | State | Evidence | Next |
|---|---|---|---|
| G0 | PASS | See "G0 evidence" below | — |
| G1 | PASS | Rust slice + persistent storage; internal tests incl. sharing/drop/atomicity; `what_if` example 9/6/13 | — |
| G2 | PASS | 14 static-algorithm + 9 diff integration tests vs independent oracles | — |
| G3 | PASS | 12 incremental-SSSP tests vs Bellman-Ford + fresh Dijkstra; counters tested on tiny graphs | — |
| G4 | PASS | 5 connectivity + 2 thread tests; public `IncrementalAlgorithm`/`Index` (+2 extension-API tests); external crate (2 tests); doctests | — |
| G5 | PASS | abi3 wheel; acceptance 8/8 + API 23/23 in fresh venvs outside the checkout; sdist install; mypy --strict — local Windows-gnu and CI (Ubuntu/Windows-MSVC 3.11–3.13, macOS 3.13) | — |
| G6 | PASS | proptest campaign 1,000 + 1,000 histories vs model oracles; stress subprocesses; 5/5 mutation controls — re-run after the kernel optimization, locally and in CI | — |
| G7 | PASS | All predeclared tests pass on smoke and standard (before and after the kernel optimization); adverse cases reported; Python E2E vs NetworkX; reduced stretch run at 1M vertices | — |
| G8 | PASS (verification) — release not claimed | verify quick/full/dist/bench; CI runs 50642800117 and 50643643684 green on all 12 jobs incl. the full profile (95.46% core line coverage); docs + demo on Pages; license and public name are owner decisions (issues #1, #2) | owner decisions |

Readiness at 0.1 (*stale*, superseded by the 0.2 state above): RELEASE_CANDIDATE_VERIFIED was not
claimed — every verification gate passed with observed CI evidence, but a release needs a license
(issue #1) and a public package name (issue #2).

## Environment (captured 2026-12-20, `build/evidence/g0/environment.json`)
- Windows 11 Home 10.0.26300, i7-12700K (20 logical CPUs), 31.7 GB RAM, ~213 GB free disk.
- rustup 1.29.4; pinned rustc/cargo 1.100.1 (`rust-toolchain.toml`); local host toolchain
  `1.100.1-x86_64-pc-windows-gnu` (MSVC VC++ workload missing). MinGW-w64 GCC 11.1.0 binutils from
  `~/.choosenim/toolchains/mingw64/bin` provide `dlltool`/`as` for PyO3 raw-dylib.
- uv 0.14.0; CPython 3.11.18, 3.12.16 (uv-managed), 3.13.17.
- PyO3 0.30.1 (abi3-py311), maturin 1.16.0 (isolated build env via `uv build`).

## G0 evidence (2026-12-20)
- `python acceptance/test_public.py --oracle-only` → Ran 2 tests, OK.
- Isolated venv (`uv venv`, CPython 3.13.17, outside repo):
  `python -I <abs>/acceptance/test_public.py` → `ModuleNotFoundError: No module named 'chronograph'`
  (exit 1); `importlib.util.find_spec('chronograph')` → None in both the isolated venv and the global
  interpreter (no foreign `chronograph` installed).
- `cargo test --locked` (gnu toolchain) → 1 passed.
- `uv build --wheel` → `chronograph_vg-0.1.0-cp311-abi3-win_amd64.whl`; installed into fresh venvs for
  3.11.18 / 3.12.16 / 3.13.17 under a temp path containing spaces; `chronograph._native.__file__` lies
  inside each venv's `sys.prefix` (provenance check). Acceptance against the skeleton wheel: 8 tests,
  6 errors (API not implemented yet) — expected at G0.
- `python scripts/verify.py --profile quick` → PASS (fmt, clippy -D warnings, cargo test 1 passed,
  oracle 2 tests). Evidence: `build/evidence/quick-20261220T113246Z/summary.json`.
- Name collision check: PyPI `chronograph` and crates.io `chronograph` exist (unrelated) → see
  `docs/decisions.md`.

## G1 evidence (2026-12-20)
- Storage: persistent radix trie (fanout 32, path copying) of node entries with independently shared,
  ID-sorted adjacency buckets (`crates/chronograph-core/src/pvec.rs`, `graph.rs`); lineage-global
  append-only symbol table (`symbols.rs`); per-commit normalized deltas in a metadata chain that never
  references ancestor graph states (`version.rs`), dropped iteratively.
- `cargo test -p chronograph-core --locked` → 16 internal tests pass, including:
  `single_sparse_edit_shares_unrelated_leaves_and_buckets` (20,000-node graph, one reweight: ≤2 leaves
  and exactly 2 buckets unshared, ≤8 trie nodes copied, pointer identity of an untouched leaf/bucket),
  `branching_and_unchanged_commits_share_the_whole_trie` (root pointer identity, O(1) branch),
  `siblings_are_isolated_from_each_other_and_from_parent`, `snapshot_survives_owner_drop_and_metadata_is_released`
  and `dropping_a_branch_releases_its_versions_but_not_siblings` (weak references),
  `deep_history_drops_without_recursion` (200,001-commit chain), `failed_edits_leave_state_and_pending_changes_untouched`
  (12 failing single/batch edits, then the commit delta holds exactly the one successful change).
- `cargo run -p chronograph-core --example what_if` → Fukuoka 9 / 6 / 13; express `Incremental`, outage
  `Rebuild` with reason; parent unchanged (output captured in quick-profile logs).

## G2 evidence (2026-12-20)
- `tests/static_algorithms.rs` (14 tests): empty, singleton, disconnected, dense random (vs Bellman-Ford
  on plain maps in `tests/common`), sparse random with zero weights, DAG, self-loops/antiparallel arcs,
  zero-weight cycles (witnesses simple and exact), documented tie policy, Unicode (no normalization, UTF-8
  byte order), 2×(2^64−1) exact, 100,000-node chain DFS/BFS/witness without recursion, insertion-order
  independence (6 shuffled orders, single and bulk inserts), incident-edge cleanup without resurrection.
- `tests/diffs.rs` (9 tests): self diff empty, unrelated lineage rejected, sibling and inverse symmetry,
  multi-commit net effects, net-zero edits, remove/restore by final membership, canonical undirected
  output, read-only snapshots, 240 random version-tree steps reconstructing targets from diffs both ways,
  distance diffs incl. disconnection/reconnection and source/lineage mismatch.
- `python scripts/verify.py --profile quick` → PASS, 40 native tests:
  `build/evidence/quick-20261220T114919Z/summary.json`.
- Diff complexity: `O(P + K log K)` (P = delta entries on both paths from the LCA, K = reported changes);
  no graph scan.
## G3 evidence (2026-12-20)
- `crates/chronograph-core/src/sssp.rs`: persistent labels `(distance, predecessor)` in a trie; incremental
  advance for insertion/decrease-only paths (seeding on strict improvement, propagation by relaxing all
  outgoing arcs in the target), rebuild with reason otherwise; correctness argument in the module docs.
- `cargo test -p chronograph-core --test incremental_sssp` → 12 passed:
  counters on tiny graphs (build/incremental/empty-commit/rebuild values asserted exactly), invalid targets
  (ancestor, sibling, foreign) without corruption and independent repeated `at`, a sibling pair kept alive
  across 100 generations (mixed incremental/rebuild, each vs Bellman-Ford), a 51-step jump with added
  nodes, reversed chain of new arcs, complete cascade (200 labels), non-improving shortcut and unreachable
  change (0 labels/scans/copies), near-global hub improvement, growth from unreachable with new zero-cost
  cycles (directed+undirected), non-monotone intermediate commit (conservative rebuild), source deletion
  (`SourceMissing`) and re-insertion (rebuild), **12,000-node graph with 201 edits inside an unreachable
  component: mode Incremental, scanned_edges=0, heap ops=0, copied_blocks=0, label trie fully shared**,
  local shortcut on a 20,000-node path (≤3 labels, ≤2 unshared leaves), 600 random history steps (directed
  and undirected) vs Bellman-Ford with witness validation and identical witnesses on replay.

## G4 evidence (2026-12-20)
- `connectivity.rs`: persistent union-find (union by size, no path compression; find `O(log n)` links ×
  `O(log_32 n)` trie reads), BFS-labelled builds, rebuild on removals.
- `tests/connectivity.rs` (5): acceptance-style modes/errors, loops/weights/isolated/redundant unions, 400
  random history steps vs model traversal (with incremental and rebuild steps), a 60-level chain of sibling
  branches with diverging unions, 4,096-node merge tree with find depth ≤ 12.
- `tests/threads.rs` (2): `Send + Sync` assertions; 8 threads branching from one snapshot, editing,
  advancing shared indexes and querying the shared parent concurrently; parent and siblings unchanged.
- Extension API (`extension.rs`): `IncrementalAlgorithm { build, advance }`, `Updated`, `DeltaPath`
  (per-commit and net changes), generic `Index<A>` with library-side lineage validation.
  `crates/chronograph-ext-example` (public API only): `SelfLoopCount` and `OutDegreeHistogram`, verified on
  two branches and deletions against fresh builds, plus a user algorithm whose error leaves graph,
  snapshots and the previous index intact, and an explicit rebuild request.
- `RUSTDOCFLAGS=-D warnings cargo doc --no-deps` clean; 5 doctests pass.
## G5 evidence (2026-12-20)
- Bindings: `crates/chronograph-python/src/lib.rs` (PyO3 0.30.1, `abi3-py311`); package `python/chronograph`
  with `__init__.py` docstring/re-exports, `_native.pyi` stubs (TypedDict stats), `py.typed`.
  Weight validation on the Python object before numeric extraction (bool/non-int → TypeError, negative →
  ValueError, > 2^64−1 → OverflowError); KeyError(id) / KeyError((u, v)); batches consumed before the graph is
  borrowed (generator errors and re-entrant generators cannot corrupt state); interpreter detached for
  traversals, SSSP/connectivity builds and `at`, diffs and bulk edge application after cloning native handles.
- `python scripts/verify.py --profile dist` → PASS (33 steps):
  `build/evidence/dist-20261220T120638Z/summary.json`. Isolated `uv build` (maturin 1.16.0) wheel
  `chronograph_vg-0.1.0-cp311-abi3-win_amd64.whl` and sdist; wheel contains only `chronograph/{__init__.py,
  _native.pyd,_native.pyi,py.typed}` + metadata (checked); for CPython 3.11.18, 3.12.16, 3.13.17: fresh venv
  under a temp path with spaces, provenance (`_native.__file__` inside `sys.prefix`), `python -I
  <abs>/acceptance/test_public.py` from outside the checkout → 8/8 OK, `tests/python/test_api.py` → 23/23 OK
  (incl. GIL-release proof, gc lifetimes, weakrefs, atomic batches, error mapping, repr, threads), examples
  `what_if.py` / `quickstart.py` / `typed_consumer.py`; `mypy --strict` on the typed consumer against the
  installed wheel → "Success: no issues found"; sdist installed from source → acceptance 8/8; external Cargo
  consumer outside the workspace → `Some(9) Some(6)`. SHA-256 sums in the evidence dir and `build/dist/SHA256SUMS`.
- Platform scope: Windows x86-64 with the windows-gnu Rust toolchain (MinGW-w64 binutils); MSVC, Linux and
  macOS builds are delegated to CI and are unverified until a run is observed.
## CI evidence
Workflow `.github/workflows/ci.yml` (read-only token, actions pinned by SHA). Runs observed with
`gh run view` and downloaded evidence artifacts:
- 50623216515 (477bcc1): all 11 jobs green — native checks (quick profile, rustdoc `-D warnings`,
  doc tests, release tests) on ubuntu/windows (MSVC)/macos; MSRV 1.88.0; dist profile ubuntu+windows ×
  CPython 3.11/3.12/3.13 and macos × 3.13 (19/19 steps each).
- 50624377616 (6381dac, G6 files): native checks FAILED — clippy `field_reassign_with_default` in
  `tests/properties.rs`, ruff RUF100 in `scripts/mutation_controls.py`. Fixed in fbfeb07/ce6d980.
- 50627070631 (fbfeb07): native checks FAILED (clippy `collapsible_if` in the bench crate) and every
  dist job FAILED at the sdist install: `cannot update the lock file ... because --locked was passed`
  (maturin trims the sdist workspace, leaving `serde_json` of the bench crate in `Cargo.lock`). Fixed
  by making `crates/chronograph-bench` a separate workspace (decision 15).
- 50632983721 (ce6d980): 11/12 green; the new `full profile` job FAILED only on coverage: 84.55%
  (1899/2246 lines) — `extension.rs` was 0% because the extension API is tested from the external
  consumer crate. The coverage step now runs core and external-consumer tests and measures core files
  only (plus new extension-API, error and connectivity tests).
- **50634311537 (a8bcf20): all 12 jobs green**, including `full profile (ubuntu-latest)`: 28 steps PASS,
  property campaign 1,000 + 1,000 histories, mutation controls 5/5, FFI pass, smoke benchmark,
  `cargo llvm-cov` line coverage **91.85% (2063/2246 core lines)**, `cargo audit` clean on both lockfiles,
  license inventory clean. Uncovered lines are listed in the job's evidence
  (`uncovered core lines (report)`), mostly accessors and `Debug` impls of the extension API (54% of
  `extension.rs` lines; now exercised by `tests/extension_api.rs`), defensive overflow branches and
  `unreachable!` arms.
- **50642800117 (1d37bf5): all 12 jobs green**; full profile 30/30 PASS; line coverage
  **95.46% (2144/2246 core lines)**, `extension.rs` 99.4% after `tests/extension_api.rs`.
- **50643643684 (1204af5, final scripts — scratch-directory cleanup): all 12 jobs green.**
- Pages workflow: runs 50627070647 (fbfeb07) through 50642800206 (1d37bf5) deploy the docs, demo and rustdoc to
  <https://yoichiozaki.github.io/chronograph/> (checked: index, docs, `demo/data.json`, rustdoc pages
  HTTP 200; the demo renders and responds in a browser).

## G6 evidence (2026-12-20)
- `tests/properties.rs` (proptest 1.12.0, shrinkable `History { branches: [Branch { parent, commits:
  [[Op]] }] }`, 7 op kinds incl. batches, weights 0..9 and 2^64−1, a 10-name space over 8 base nodes so
  many edits must fail). A model-only simulator decides every expected outcome; histories are filtered to
  ≥20 *successful* edits. Checks after every commit: content vs plain maps, failing-edit atomicity,
  SSSP vs Bellman-Ford (+ witness validity) advanced from the parent and jumped from the root,
  connectivity vs traversal, `A diff A` empty, reverse diff = inverse, insertion-only monotonicity and
  no component split; a pseudo-random retained ancestor/sibling is rechecked after each branch.
- Quick (PR) subset: 64 histories per test, fixed seeds 0xC0FFEE / 0xBEEF (part of `cargo test`).
- Full campaign: `CHRONOGRAPH_PROPTEST_CASES=1000 CHRONOGRAPH_PROPTEST_SEED=20261220 cargo test --release
  -p chronograph-core --test properties -- --nocapture` → PASS; directed: 1,000 histories, 70,459 edits
  (45,371 expected failures), 19,614 commits, 15,652 incremental + 2,695 rebuild advances; undirected:
  1,000 histories, 70,277 edits (45,676 expected failures), 19,575 commits, 15,424 incremental + 2,943
  rebuild advances; max depth 15 (log: `build/evidence/g6-full-campaign.log`).
- `commuting_edits_yield_equal_content` (disjoint edit sets in either order / commit split → equal content).
- `tests/stress.rs`: the test binary re-executes itself; release run: `CHILD OK 1000000 commits`
  (deep-history drop on a 256 KiB stack) and `CHILD OK 100000-vertex chain` (DFS/BFS/witness on a 256 KiB
  stack).
- `python scripts/mutation_controls.py` → PASS (`build/evidence/mutation-controls-20261220T121923Z/`):
  in a disposable copy, 5/5 mutants caught by their named tests in `tests/controls.rs` — wrong undirected
  orientation → `undirected_insertion_seeds_both_orientations`; skipped decrease propagation →
  `weight_decrease_propagates_to_descendants`; misreported rebuild → `deletion_is_reported_as_rebuild`;
  shared sibling state (depth-keyed cache) → `sibling_results_are_independent`; stale union after deletion
  → `edge_deletion_rebuilds_components`. The quick property campaign also failed on mutant 2 and wrote
  minimized reports (seed, replay command, parent selectors, expected vs actual); both reductions are
  promoted as `regression_reduction_propagation_{directed,undirected}` and verified to fail on the mutant.
  The original checkout is never modified.

## G7 evidence (2026-12-20)
Harness: `crates/chronograph-bench` (separate workspace, release `codegen-units=1`, `lto=thin`),
`scripts/bench.py` (one method per process, 1 warm-up + 5 measured repetitions, rotated order, peak RSS
per child from the OS), `scripts/bench_report.py` (refuses incomplete/inconsistent inputs or any oracle
mismatch; `--compare` for before/after). Every smoke and standard scenario is verified on all vertices
against an independent oracle outside timed blocks: 0 mismatches in every run below. Tables and
narrative: `docs/performance.md`.

| Run (build/bench/…) | Library | Processes | Result |
|---|---|---|---|
| `smoke-pilot` | before optimization | 360, 0 failures | predeclared tests PASS (*stale for absolute numbers*) |
| `standard-20261220` | before optimization | 360, 0 failures | predeclared tests PASS; exposed slow fresh recomputation (A/B 0.37–0.72) — *kept as "before"* |
| `verify-smoke-full-20261220T133818Z` | optimized | 360, 0 failures | predeclared tests PASS |
| `standard-20261220-opt` | optimized | 360, 0 failures | predeclared tests PASS (below) |
| `python-smoke-20261220`, `python-standard-20261220` | optimized wheel | 18 + 18, 0 failures | Python E2E vs `networkx` 3.7 |
| `target-20261220` | optimized | see "Target" below | reduced stretch run |

Predeclared tests, `standard-20261220-opt` (50,000 vertices, 300,000 arcs, 100 branches × 30 edits):
- `local` cohort qualifies: 2,500/2,500 scenarios improve ≥ 1 and ≤ 1% of distances — PASS.
- Median paired branch→probe B/C ≥ 2.0 on `local`: ring 59.6×, grid 52.7×, components 10.9×, hub 61.7×,
  chain 223× (500 pairs each) — PASS.
- Retained bytes per sibling, C vs A (100 siblings each): 88.0–98.4% lower (C 99–734 KiB, A 6.0–6.1 MiB) — PASS.

Adverse cases (reported, not hidden): incremental propagation through most of the graph is slower than a
fresh build — B/C 0.43 (chain global), 0.47 (chain decrease), 0.63 (grid global), 0.87 (ring global);
deletions/increases rebuild (B/C 0.97–1.05); ingestion into the persistent structure is 14.5–22× slower than
building adjacency arrays for directed graphs (83–115 ms vs 5.1–5.7 ms; 7–8× undirected). Whole workflow (all cohorts, 600 scenarios, incl. setup):
C vs A 2.11× ring, 1.75× grid, 7.36× components, 2.99× hub, 1.02× chain; connectivity 3.7–5.1×.

Kernel optimization (decision 16): attribution probe (temporary, not committed) on a 50,000/300,000 graph:
`(u128, &str)` heap 31–34 ms → cached ID ranks + `u64` keys 13–17 ms, identical labels; rank table 0.2 ms
(sorted interning) / 4.3 ms (shuffled). Before → after (`--compare`): method B geometric mean 0.55×
(0.42–0.64), C 0.81×, A (control, unchanged code) 0.97× (0.89–1.01) — shortest paths; connectivity: all methods 1.01–1.03×
(A 0.96–1.08); A/B on connected workloads
0.37–0.72 → 0.83–1.10. Run hygiene: 17 measured processes of `standard-20261220-opt` ran 1.5–2.5× longer
while the host compiled tests (23:00:50–23:02:57); they remain in the data and are disclosed.

Python E2E (installed wheel; one method per process; first 10 scenarios per cohort verified against
NetworkX on all vertices): standard ring, matched first 10 scenarios per cohort — local: B 10.5 ms,
C 0.17 ms, NetworkX 450 ms; delete: B 10.5 ms, C 10.6 ms, NetworkX 463 ms. Smoke: local B 123 µs,
C 19.3 µs, NetworkX 4.22 ms.

Target (stretch), `target-20261220`, reduced and labelled: 1,000,000 vertices / 10,000,000 arcs, ring,
SSSP only, 10 branches × 100 edits per cohort, 1 warm-up + 3 measured repetitions, 24 processes, 0
failures; sampled verification (2,000 seeded random vertices per scenario vs a full oracle Dijkstra, 0
mismatches). Pilot estimate 3.8 GB peak for A's retained siblings vs a 5.7 GB cap (50% of available RAM)
→ no retain limit; measured peaks 2.8 GiB (A), 2.0 GiB (B, C). Predeclared tests PASS: local 30/30
qualify; B/C local 523×; retained bytes per sibling C 5.2 MiB vs A 183 MiB (97.2% lower). Other cohorts:
nonimproving 839×, decrease 705×, global (59% affected) 1.47×, delete 1.00× (rebuild), mixed 1.08×;
A/B 0.81–0.85; whole workflow C vs A 1.60×. The full target configuration is **BLOCKED** (time, not
memory): 5 workloads × 2 kinds × 2 families × 3 methods × 6 repetitions = 360 processes with 6,000
SSSP scenarios each at 0.6–1.5 s per scenario including sampled verification — several hundred hours on
this host. Command for a dedicated host (memory is capped automatically by the pilot):
`python scripts/bench.py --profile target --reps 5 --warmup 1`.

## G8 evidence (2026-12-20)
- `scripts/verify.py` profiles quick / full / dist / bench with machine-readable evidence
  (`build/evidence/<profile>-<timestamp>/summary.json`, one log per step; failing steps print their
  last 40 lines). Local results: see "Local verification" below.
- CI: see "CI evidence"; final run 50642800117 green on all 12 jobs (full profile on Linux included).
- Tools: `cargo-llvm-cov` 0.9.4 and `cargo-audit` 0.23.0 installed from release archives after
  checking the GitHub-published SHA-256 digests (locally into `~/.cargo/bin`; in CI with pinned digests);
  `llvm-tools` component added to the gnu toolchain (coverage still impossible there, see FAQ).
- `cargo audit --deny warnings`: 0 advisories (root lockfile 32 crates; benchmark lockfile 13 crates).
  License inventory: 29 third-party crates, none copyleft-only (`r-efi`, a UEFI-only transitive
  dev-dependency, offers `MIT OR Apache-2.0` besides LGPL).
- Documentation: README (five-minute first branch with real output), `docs/{semantics, algorithms,
  extension, performance, verification, faq, release-checklist, decisions}.md`, CONTRIBUTING,
  SECURITY, CHANGELOG. GitHub Pages: <https://yoichiozaki.github.io/chronograph/> (docs, interactive demo
  whose data is produced by the real library at build time, rustdoc).
- Repository: <https://github.com/yoichiozaki/chronograph> (public, as authorized by the owner). Issues:
  #1 license decision, #2 public package names, #3 local MSVC verification. No package was published.

## Local verification (final code, 2026-12-21 00:13–00:25 JST)
Windows 11, windows-gnu toolchain (selected automatically), CPython 3.11.18 / 3.12.16 / 3.13.17.
- `python scripts/verify.py --profile quick` → **PASS** (10/10): fmt, clippy `-D warnings` (workspace and
  benchmark workspace), 85 native tests passed (2 ignored: stress child entry points), 3 benchmark-harness
  tests, Tokyo example, ruff check/format, acceptance oracle. `build/evidence/quick-20261220T151349Z/`.
- `python scripts/verify.py --profile full` → 25 PASS + 1 **UNAVAILABLE** (line coverage: the windows-gnu
  toolchain has no profiler runtime) → exit 1 by design. Release tests 85 passed; rustdoc `-D warnings`;
  doc tests 5; property campaign 1,000 + 1,000 histories (70,459 / 70,277 edits, 19,614 / 19,575 commits,
  identical to G6); mutation controls 5/5 caught; FFI pass (fresh wheel, API 23/23, acceptance 8/8);
  smoke benchmark + report (`build/bench/verify-smoke-full-20261220T151406Z`); `cargo audit` clean on
  both lockfiles; license inventory clean. Coverage evidence comes from CI (95.46%, run 50642800117).
  `build/evidence/full-20261220T151406Z/`; re-run after scratch-directory cleanup was added to the
  scripts: identical result, `build/evidence/full-20261220T152352Z/`.
- `python scripts/verify.py --profile dist` → **PASS** (33/33): isolated wheel and sdist (maturin 1.16.0),
  packed-file and metadata checks, CPython 3.11/3.12/3.13 fresh venvs under a temp path with spaces
  (provenance, acceptance 8/8 with `-I` from outside the checkout, API tests 23/23, examples, `mypy
  --strict`), sdist install from source + acceptance, external Cargo consumer.
  `build/evidence/dist-20261220T151512Z/` and, after the cleanup change, `build/evidence/dist-20261220T152444Z/`
  (33/33 PASS; SHA-256 sums in `build/dist/SHA256SUMS`). Scratch directories are now deleted after each
  profile (`CHRONOGRAPH_KEEP_TEMP=1` keeps them).
- Fresh-clone check (2026-12-21 00:32 JST): `git clone https://github.com/yoichiozaki/chronograph` (HEAD
  4ff7a05) into `%TEMP%\chronograph clean check\`, then exactly the commands of the final report: `uv build
  --wheel`, `uv venv .venv` (CPython 3.12.16), `uv pip install --python .venv <wheel>`, `examples\what_if.py`
  (exit 0), `python -I acceptance\test_public.py` → 8/8 OK, `cargo run -p chronograph-core --example
  what_if`, `scripts\verify.py --profile quick` → 12/12 PASS, `scripts\bench.py --profile smoke` → 0
  failures and `bench_report.py` predeclared tests PASS — 82 s in total. The clone was deleted afterwards.
- Benchmarks were run with the same scripts the `bench` profile calls (`scripts/bench.py`,
  `scripts/bench_report.py`); see G7 for run IDs and exact commands (`manifest.json` of each run).

## Platform matrix (0.1, *stale*: see the 0.2 matrix above)
| Platform | Scope | Status |
|---|---|---|
| Windows 11 x86-64, Rust `x86_64-pc-windows-gnu` + MinGW binutils, CPython 3.11.18 / 3.12.16 / 3.13.17 | build, native tests, property campaign, stress, mutation controls, wheel + sdist installed tests, benchmarks | VERIFIED_LOCAL (coverage UNAVAILABLE locally) |
| Windows x86-64, MSVC (GitHub `windows-latest`), CPython 3.11–3.13 | quick profile, release tests, dist profile | PARTIAL — CI only (issue #3) |
| Linux x86-64 (GitHub `ubuntu-latest`), CPython 3.11–3.13 | quick, full (incl. coverage), dist | PARTIAL — CI only |
| macOS arm64 (GitHub `macos-latest`), CPython 3.13 | quick, release tests, dist | PARTIAL — CI only |
| MSRV Rust 1.88.0 (Linux) | `chronograph-core` build + lib tests | PARTIAL — CI only |
| Other platforms, free-threaded CPython, PyPy, CPython ≤ 3.10 | — | not supported / not tested |

## Remaining risks (0.1, *stale*: see the 0.2 list above)
- Deletions and weight increases always rebuild; edits that improve most of the graph run up to 2.3×
  slower incrementally than a fresh build (measured, documented).
- Ingestion into the persistent structure is 14.5–22× slower than building plain adjacency arrays for
  directed graphs (35× at 1M vertices; 7–8× for undirected graphs).
- Benchmarks come from one Windows workstation with the gnu toolchain; no MSVC-built or Linux numbers.
- No serialization, compaction or merge (non-goals of 0.1); interned IDs of dropped branches stay in
  the lineage until it is dropped.
- License and public name undecided (issues #1, #2).
- Wheel builds are not bit-for-bit reproducible on the local gnu toolchain (two dist runs produced
  different wheel SHA-256 values, 36f09b… and 468d9d…; the sdist was identical, df3321…).
