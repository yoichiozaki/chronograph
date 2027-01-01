# Chronograph

<img src="site/assets/icon.svg" alt="" width="128" align="right">

Versioned graph computation for "what if" questions. Build a weighted graph, freeze immutable
versions, branch cheaply from any version, compare and merge versions, and keep shortest-path,
connectivity, strong-component, triangle, k-core, maximum-flow and PageRank indexes — and Datalog
rules, OWL 2 RL reasoning, SHACL validation and standing queries — up to date **incrementally** as
branches add, remove or reweight links. Attributes, multigraphs, time travel, durable
repositories, Cypher queries and updates, RDF 1.2 and SPARQL, ontology alignment, exact linear
programming, 300+ algorithms, data frames in and out, a WebAssembly build with a browser playground
and GPU kernels round it out. A Rust core with Python bindings; no service, credentials or network needed.

[![Constellation in a browser: a globe with satellites and the fastest routes from Tokyo, a counter at 50,700 versions per second, and a timeline of the last five minutes](site/demo/constellation/preview.jpg)](https://yoichiozaki.github.io/chronograph/demo/constellation/)

**A graph that never holds still, [live in your browser](https://yoichiozaki.github.io/chronograph/demo/constellation/):**
4,408 satellites fly over 120 cities. Every link that appears, disappears or changes its latency is
a version of the network, some 50,000 per second, and the fastest routes are exact in each of them.
Go back to any of the last half million versions, or let a solar storm take out satellites on a
branch ([how it works](docs/constellation.md)).

> **Status: 0.5.0, alpha.** [`chronograph-vg`](https://pypi.org/project/chronograph-vg/) on PyPI and
> [`chronograph-core`](https://crates.io/crates/chronograph-core) on crates.io; a minor version can still
> change the API ([stability](docs/stability.md)).
> Licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE), at your option.
> Verified platforms and evidence: [`STATUS.md`](STATUS.md). Documentation, demos and the
> in-browser [Playground](https://yoichiozaki.github.io/chronograph/playground/):
> <https://yoichiozaki.github.io/chronograph/>.

```python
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
fast = paths.at(express.commit("new link"))     # incremental: only the new arc is examined

outage = base.branch()
outage.remove_edge("Nagoya", "Osaka")
slow = paths.at(outage.commit("closure"))       # default policy: a true rebuild, never a stale answer

assert (paths.distance_to("Fukuoka"), fast.distance_to("Fukuoka"), slow.distance_to("Fukuoka")) == (9, 6, 13)
assert (fast.mode, slow.mode) == ("incremental", "rebuild")
assert paths.diff(slow) == {"Osaka": (5, 9), "Fukuoka": (9, 13)}

live = cg.sssp(base, "Tokyo", policy="dynamic")  # repairs closures and slowdowns incrementally
assert live.at(outage.commit("closure, again")).mode == "incremental"
```

## Beside other tools

You can do each of these jobs with other software, and each time something about it is hard: a copy of the graph for
every scenario, a dynamic algorithm that knows only the last state, Git conflicts where nothing is wrong, inferences that
stay when their reason is gone. [Compared with other tools](docs/alternatives.md) goes through nineteen jobs: how others do
them, what is hard about that, what Chronograph does instead, and when you should take the other tool.

Most of them are measured with the tools themselves, on a network of 20,000 nodes and 120,000 edges and on 10,000 triples.
All tools must give the same answers:

<!-- ALTERNATIVES summary:START -->
| | Chronograph | The best of the others | |
| --- | ---: | ---: | --- |
| A what-if scenario: ten changes to a network, and which distances they change | 0.048 ms | NetworKit: 0.11 ms | **2.3 times** less |
| One change of a stream, and a distance after it | 5.6 µs | NetworKit: 4.6 µs | 1.2 times more |
| Memory for one more version | 15 KiB | pyrsistent: 13 KiB | 1.2 times more |
| What has changed between two versions | 0.0032 ms | SciPy: 1.5 ms | **450 times** less |
| Another version in a repository on disk | 1.4 ms | DoltLite: 0.51 ms | 2.8 times more |
| Code for NetworkX as it is: betweenness from 100 nodes | 117 ms | nx-parallel: 3,812 ms | **33 times** less |
| The answer of a SPARQL query after a change | 0.14 ms | Oxigraph: 1.9 ms | **14 times** less |
| The answer of a Cypher query after a change | 0.066 ms | Ladybug: 2.7 ms | **41 times** less |
| All inferences (OWL 2 RL) after a change | 0.53 ms | reasonable: 164 ms | **310 times** less |
| A SHACL report after a change | 0.019 ms | pySHACL: 283 ms | **15,000 times** less |
| Reading a Turtle file | 8.8 ms | Oxigraph: 14 ms | **1.6 times** less |
| All distances in a graph that does not change | 8.8 ms | NetworKit: 5.4 ms | 1.6 times more |
| PageRank of a graph that does not change | 14 ms | NetworKit: 3.5 ms | 3.9 times more |
<!-- ALTERNATIVES summary:END -->

What follows a change is much cheaper than to compute again; what is computed once is not. **[See it in your
browser](https://yoichiozaki.github.io/chronograph/demo/beside/):** *what if this road were closed?*, asked for every road of
a town, by hand on the left and with Chronograph on the right.

[![Side by side: two maps of a town, on which a road has the colour of the delay that its closure would cause. By hand, a quarter of the 17,926 roads is done after 2.0 seconds; with Chronograph, all of them were done after 0.9](site/demo/beside/preview.jpg)](https://yoichiozaki.github.io/chronograph/demo/beside/)

## What you get

| | |
|---|---|
| Graphs | Directed or undirected graphs, isolated nodes, self-loops, exact integer weights `0..=2**64-1`, string IDs compared byte-wise (no normalization); [multigraphs](docs/semantics.md#multigraphs) with keyed parallel edges; typed [attributes](docs/semantics.md#attributes) (bool, 64-bit int, float, str, lists, maps) on nodes and edges, versioned like the rest. |
| Versions | `Graph` is a mutable workspace; `commit()` returns an immutable `Snapshot`; `Snapshot.branch()` starts an independent workspace in O(1). History, ancestry and common-ancestor queries; optional commit [timestamps with time travel](docs/semantics.md#timestamps-and-time-travel) (`as_of`, `ancestor`, `parent` rebuild earlier versions exactly) and [new histories](docs/semantics.md#endless-histories-without_history) that bound the memory of an endless stream (`without_history`); [corrections](docs/semantics.md#corrections-rebase-amend-and-revert) with `rebase`, `amend` and `revert`. |
| Diffs and merges | `diff(a, b)` between any two versions of a lineage (net added/removed nodes and edges, weight and attribute changes); three-way `merge(ours, theirs)`, which starts from what both sides contain also when they were merged before and lets nodes follow from their edges [where that is what they mean](docs/semantics.md#nodes-implied-by-their-edges), as in RDF, and `Graph.apply_diff` (cherry-pick, revert), with every conflict reported and nothing changed on failure, or [settled](docs/semantics.md#settling-conflicts) by a side or by a function of yours; change-set algebra (`inverse`, checked composition `then`), `diff_by_content` across lineages, SHA-256 `content_digest`, per-node, per-edge and per-attribute histories. |
| Repositories | [Durable repositories](docs/semantics.md#repositories) shared by processes and machines: content-addressed `commit_id`s equal in every process, verified immutable objects, compare-and-swap refs, `publish` (replays on a moved tip), serializable `update`, `transaction()`, [checks](docs/recipes.md#guard-a-shared-branch-with-a-check) that every new tip has to pass, merges that keep both of their sides, garbage collection (`gc`), [packs](docs/semantics.md#packs-for-long-histories) for long histories, [`verify` and `repair`](docs/semantics.md#check-and-repair) after a disk has failed, and replication with `push`, `fetch`, `pull` and `clone_to`, also [over HTTP and HTTPS](docs/semantics.md#replication-over-http) with a server that knows [who pushes](docs/recipes.md#several-teams-one-server) and can [refuse it](docs/semantics.md#a-server-that-checks-what-is-pushed). [Commands](docs/python-api.md#repository-commands) do the same from a shell. |
| Incremental indexes | Persistent shortest paths (`sssp`, from a source or, reversed, to a target), connectivity (undirected or weak), strongly connected components with exact reachability, triangle counts and clustering, core numbers (k-cores), maximum flow with the canonical minimum cut, minimum spanning forests, dominator trees and PageRank with a proven error bound, all moving to descendant versions with `at()` (PageRank and `local_index`, which keeps any node-local function current, to any version of the lineage); so do [Datalog](docs/datalog.md) programs, RDFS / OWL 2 RL [reasoners](docs/ontology.md), [SHACL validators](docs/shacl.md) and [standing queries](docs/standing-queries.md). The default *conservative* policy updates incrementally on insertions (and cost decreases) and rebuilds otherwise; the *dynamic* policy also repairs removals. Exact answers (distances, components, reachability, counts, core numbers, flow values, minimum cuts, spanning forests and dominator trees) always equal a fresh build, while a shortest-path witness may be another path of the same cost; PageRank stays within its error bound, and `local_index` values equal a fresh computation for functions that depend only on their radius. `stats` record the work and, for the shortest-path, connectivity, strong-component, triangle, core, flow, spanning-forest and dominator indexes, every rebuild reason. |
| Queries | [`cg.query(snapshot, text, params)`](docs/query.md) on any version and [`cg.execute(graph, text, params)`](docs/query.md#changing-a-workspace) on a workspace: an openCypher subset (patterns with labels, types and variable-length trails, shortest paths, `WHERE`, `WITH`, `UNWIND`, `OPTIONAL MATCH`, `UNION`, `CASE`, aggregation, ordering, parameters) with `CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE` and `FOREACH` applied atomically and deterministically (the revised semantics of Green et al., checked with the openCypher TCK); [SPARQL 1.1](docs/sparql.md) queries and updates over RDF, with the triple terms and annotations of SPARQL 1.2. For both languages, [standing queries](docs/standing-queries.md) kept current across versions with row-level change feeds, and [`query_history`](docs/recipes.md#ask-when-something-was-the-case): which rows a query has had in the past, and when. [`explain`](docs/slow-queries.md) shows how a query is answered. |
| Knowledge graphs | [RDF 1.2](docs/rdf.md) interchange (N-Triples, N-Quads, Turtle, TriG, RDF/XML and JSON-LD, with triple terms and annotations; RDFC-1.0 canonicalization): every triple is a keyed parallel edge, so ontology releases diff, merge and branch like any graph, also [as files in Git](docs/git.md); incremental [Datalog](docs/datalog.md) with recursion, stratified negation, aggregates and explanations; RDFS and OWL 2 RL [reasoning, ontology alignment, coherence repair and integration](docs/ontology.md), also with [rules of your own](docs/ontology.md#rules-of-your-own); [SHACL validation](docs/shacl.md) with constraints written in SPARQL, recursive shapes, and the reasons why a value fails. Checked with the W3C test suites and against rdflib, owlrl and pyshacl. |
| Algorithm library | [`chronograph.algorithms`](docs/library.md): more than 300 static algorithms in the spirit of NetworkX on any snapshot — paths (also with fractional or negative costs and time-respecting paths), distances, components, centralities, clustering, communities (Louvain, Leiden, label propagation, ...), matchings, flows and cuts, cliques, coloring, isomorphism and Weisfeiler–Lehman hashing, spectral measures, planarity, chordal graphs and tree decompositions, traveling salesman tours, random walks and personalized PageRank, layouts, operators, [exact linear programming](docs/linear-programming.md) with verified certificates, warm starts and integer variables, and multicommodity flows — plus [`chronograph.generators`](docs/library.md#generators) (40 classic, named and seeded random graphs). Deterministic (ties by ID, explicit seeds) and checked against NetworkX's pure-Python implementations, brute force and exact linear algebra. |
| NetworkX backend | Code written for NetworkX [runs natively as it is](docs/networkx.md), with `backend="chronograph"` or with [the settings](docs/networkx.md#settings) of NetworkX for a whole program: 247 functions, which give what NetworkX gives, the order of the nodes and the choice among equal results included. And every version is a graph for them: `nx.pagerank(version)`. |
| Persistence and interop | Canonical, versioned, checksummed [snapshot format](docs/format.md); atomic `save`/`load`; pickling; `from_edges`, `from_networkx`, `to_networkx` (multigraphs and attributes included); [`from_arrow` and `to_arrow`](docs/semantics.md#arrow-tables) for PyArrow tables and the data frames of Polars, pandas and DuckDB; [`to_csr`](docs/recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit), arrays for SciPy, igraph, rustworkx and NetworKit; [`rdf.from_rdflib` and `rdf.to_rdflib`](docs/rdf.md#rdflib-graphs). |
| Browsers and GPUs | A dependency-free [WebAssembly build](docs/wasm.md) with a JSON API and the in-browser [Playground](https://yoichiozaki.github.io/chronograph/playground/); [GPU kernels](docs/gpu.md) (wgpu: Vulkan, DirectX 12, Metal) for breadth-first levels, shortest paths and components (exact) and PageRank. |
| Python | Typed (`py.typed`, stubs verified with `mypy.stubtest`), exception classes that also subclass the built-ins, GIL released during native work, thread-safe workspaces; Ctrl+C and [time limits](docs/python-api.md#stopping-long-calls) stop a call and leave nothing half-done; CPython 3.11–3.15 and free-threaded 3.14t/3.15t. |
| Rust | `chronograph-core` crate: the same API plus `IncrementalAlgorithm` / `Index` to add your own versioned algorithms without touching storage, and `algorithms::compressed_adjacency` for zero-copy access to a snapshot's CSR arrays. |

Paths and algorithms run inside one version; time-respecting paths read contact times from edge
attributes of that version, and commit timestamps order the versions themselves.


**See it at scale:** the [Resilience Lab](docs/resilience-lab.md) assesses a synthetic national
supply network against 2,000 simulated disasters (one branch each, and a chain of branches for
every recovery), estimates its expected annual loss with illustrative hazard frequencies and plans
investments with three-way merges, checked against an exact branch-and-bound search. Its
[interactive page](https://yoichiozaki.github.io/chronograph/demo/resilience/) plays disasters and
whole simulated years day by day on a map: goods flow, lanes break, regions run short and repairs
bring the goods back, on today's network and on the planned one. The
[Ontology Studio](docs/ontology-studio.md) integrates two ontologies end to end in the browser:
alignment, OWL 2 RL reasoning, repair of the incoherence it finds, SHACL validation of case
reports, two curators' branches merged with their conflicts, SPARQL and Cypher queries, and export
with provenance. Every step is a commit, and the reasoner, the validator and a standing query
follow every version incrementally —
[interactive page](https://yoichiozaki.github.io/chronograph/demo/ontology/).

Read next: [Compared with other tools](docs/alternatives.md) · [Python API](docs/python-api.md) · [algorithm library](docs/library.md) ·
[query language](docs/query.md) · [standing queries](docs/standing-queries.md) · [slow queries](docs/slow-queries.md) ·
[RDF](docs/rdf.md) · [SPARQL](docs/sparql.md) · [Datalog](docs/datalog.md) ·
[ontologies](docs/ontology.md) · [SHACL](docs/shacl.md) · [graphs in Git](docs/git.md) ·
[linear programs](docs/linear-programming.md) · [Constellation](docs/constellation.md) ·
[Resilience Lab](docs/resilience-lab.md) · [Ontology Studio](docs/ontology-studio.md) ·
[WebAssembly](docs/wasm.md) · [GPU kernels](docs/gpu.md) ·
[recipes](docs/recipes.md) · [semantics](docs/semantics.md) ·
[algorithms and complexity](docs/algorithms.md) ·
[snapshot format](docs/format.md) · [extension API](docs/extension.md) ·
[performance](docs/performance.md) · [research survey](docs/research.md) ·
[verification](docs/verification.md) ·
[stability and support](docs/stability.md) · [FAQ](docs/faq.md) ·
[decision log](docs/decisions.md) · [changelog](CHANGELOG.md).

## Install

```bash
pip install chronograph-vg          # the module is called chronograph
cargo add chronograph-core          # the engine, for programs in Rust
```

The wheels need no compiler and no other package. They are for CPython 3.11–3.15 and its free-threaded builds
3.14t and 3.15t on Linux, macOS 11+ and Windows, each on x86-64 and ARM64
([platforms](docs/stability.md#supported-platforms)).

The distribution is named `chronograph-vg` because the PyPI name `chronograph` belongs to an unrelated
stopwatch library. Do not install that one in the same environment: both provide the top-level module
`chronograph`.

### Build it from the source (five minutes)

Requirements: Rust (the repository pins 1.100.1 in `rust-toolchain.toml`; `rustup` installs it),
CPython 3.11–3.15 and [uv](https://docs.astral.sh/uv/) (or `pip` + `maturin==1.16.0`).

```bash
git clone https://github.com/yoichiozaki/chronograph && cd chronograph
uv build --wheel --out-dir dist                     # isolated build with maturin 1.16.0
uv venv .venv && uv pip install --no-cache --python .venv dist/chronograph_vg-0.5.0-*.whl
.venv/bin/python examples/quickstart.py
```

PowerShell (Windows; native commands do not expand `*`, so pass the wheel path explicitly):

```powershell
git clone https://github.com/yoichiozaki/chronograph; cd chronograph
uv build --wheel --out-dir dist
uv venv .venv
uv pip install --no-cache --python .venv (Get-ChildItem dist\*.whl).FullName
.venv\Scripts\python examples\quickstart.py
```

`--no-cache` installs the wheel just built: otherwise uv reuses its cached copy of an earlier
wheel with the same file name, and the version does not change between commits.

`uv build --wheel --python 3.11` produces the `cp311-abi3` wheel for GIL-enabled CPython 3.11–3.14;
building with free-threaded 3.14 gives a `cp314-cp314t` wheel and with CPython 3.15 (either build)
a `cp315-abi3.abi3t` wheel — see [stability](docs/stability.md#supported-platforms). On Windows
without the Visual C++ build tools, see
[troubleshooting](docs/faq.md#windows-without-visual-studio-c-build-tools).

## Your first branch

[`examples/quickstart.py`](examples/quickstart.py) builds a small road network, branches twice,
advances an index into each branch, diffs the two branches, then shows the dynamic policy, a
reverse index and serialization:

```python
g = cg.Graph(directed=False)
g.add_nodes(["depot", "north", "south", "harbor"])
g.add_edges([("depot", "north", 4), ("depot", "south", 6), ("north", "harbor", 5), ("south", "harbor", 2)])
base = g.commit("baseline network")
paths = cg.sssp(base, "depot")

bridge = base.branch()                       # O(1): shares all storage with `base`
bridge.add_node("bridge")
bridge.add_edges([("depot", "bridge", 1), ("bridge", "harbor", 1)])
a = bridge.commit("new bridge")

works = base.branch()
works.set_weight("depot", "north", 9)        # a cost increase
b = works.commit("road works")

pa, pb = paths.at(a), paths.at(b)
d = cg.diff(a, b)                            # siblings can be compared directly
```

Actual output (CPython 3.13, Windows, wheel built from this repository):

```text
Snapshot(version_id='1:0', parent_id=None, message="baseline network", directed=False, nodes=4, edges=4)
baseline depot->harbor: 8 ['depot', 'south', 'harbor']
bridge: incremental 2 ['depot', 'bridge', 'harbor']
works:  rebuild 8 reason: weight of edge ("depot", "north") increased from 4 to 9 in version 1:2
distance changes baseline->bridge: {'harbor': (8, 2), 'south': (6, 4)}
distance changes baseline->works:  {'north': (4, 9)}
structural diff bridge->works:
  added nodes:    []
  removed nodes:  ['bridge']
  added edges:    []
  removed edges:  [('bridge', 'depot', 1), ('bridge', 'harbor', 1)]
  weight changes: [('depot', 'north', 4, 9)]
components: 1 | depot~harbor: True
the baseline is untouched: [('depot', 'north', 4), ('depot', 'south', 6), ('harbor', 'north', 5), ('harbor', 'south', 2)]
works (dynamic policy): incremental 8 1
distances to the harbor: {'depot': 8, 'harbor': 0, 'north': 5, 'south': 2}
restored: new bridge 5 nodes, 6 edges
history of scenario A: ['baseline network', 'new bridge']
```

## Rust

```rust
use chronograph_core::{Error, Graph, ShortestPaths, SsspOptions, UpdateMode, UpdatePolicy, merge};

fn main() -> Result<(), Error> {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"])?;
    g.add_edges([("a", "b", 2), ("b", "c", 2)])?;
    let v1 = g.commit("v1");
    let p = ShortestPaths::build_with(&v1, "a", SsspOptions::new().with_policy(UpdatePolicy::Dynamic))?;
    let mut w = v1.branch();
    w.add_edge("a", "c", 1)?;
    let p2 = p.at(&w.commit("shortcut"))?;
    assert_eq!((p2.distance_to("c")?, p2.mode()), (Some(1), UpdateMode::Incremental));
    let mut other = v1.branch();
    other.remove_edge("b", "c")?;
    let merged = merge(p2.snapshot(), &other.commit("closure"), "merge")?;
    assert_eq!(p2.at(&merged)?.distance_to("c")?, Some(1));
    Ok(())
}
```

Run the Rust version of the Tokyo example: `cargo run -p chronograph-core --example what_if`.

## Performance in one paragraph

Measured, not promised — [docs/performance.md](docs/performance.md) has the methodology, the tables
and the adverse cases. On a 50,000-vertex, 300,000-arc graph (0.2.0, Windows 11, i7-12700K),
advancing a shortest-path index into a branch whose edits improve nothing or at most 1% of the
distances was 9.8–220× faster (median, paired) than recomputing on the same branch; with the opt-in
dynamic policy, branches that delete edges were 9.4–69× faster on four of five workloads. Each
retained sibling version cost 0.1–0.7 MiB of live heap versus about 6 MiB for an independent
adjacency copy (0.4.0, measured before and after on the same day: 3.5–41% less, as each retained
branch stores about half the graph bytes). An edit that improves almost every distance cost up to
1.23× a fresh build in 0.2.0 and breaks even in 0.4.0 (0.99–1.09×). The losses are just as real: a
deletion that detaches most of the graph costs 12% more than a rebuild under the dynamic policy
(and deletions gain nothing under the default policy), updates that visit many nodes became slower
with the 0.4.0 storage layout (core numbers by 6–53%), a fresh Dijkstra over the persistent structure is about 1.5× slower than over plain
arrays (cheap branching roughly offsets that per scenario), and ingesting a directed graph costs
8–12× more than building adjacency arrays (14–34× at 1M vertices) — recovered after 5–11 what-if
scenarios. Through Python, one branch-edit-query cycle took 0.15 ms incrementally and 10.3 ms with a
fresh index, against 443 ms for NetworkX copy + Dijkstra on the same plans. The 0.3 analytics
indexes on the same graph size with 30-edit branches: triangles 177–957× and core numbers
17.6–88.8× faster than a fresh build in every cell, maximum-flow insertions proved by cut reuse in
9–19 µs (up to 38,578×), strong components 482–713× for insertions on three workloads and
2.4–850× for deletions on four — and 0.64–0.89× in the four measured cells where incremental work
does not pay (cycles closed through much of the graph, a ring cut, a flow connecting previously
disconnected terminals). Measured again in 0.4.0 after certificates and boundary lists for strong
components and earlier rebuilds of wide cycles and zero flows: 4.33× for the ring cut, 77.9× for the
cycles of `components`, 0.99× for zero flows and 0.95× on `chain`, where every update still
rebuilds ([performance](docs/performance.md#040-index-runs)); the new spanning-forest and
dominator-tree indexes were 12.8–498× and 4.4–705× faster than fresh builds except on path-shaped
forests (0.63–1.45×), on deletions under shallow dominator trees, which rebuild (0.99–1.03×), and on
insertions that make whole components reachable (0.80×). Measured beside 0.4.0 in the same night, 0.5 takes as
long for shortest paths and connectivity (geometric means 0.98–1.01) and keeps the speedups of the
other indexes within −20% and +11%, but for deletions from a maximum flow on `grid`, where it doubled
([check](docs/performance.md#05-against-040)). The 0.4 [GPU kernels](docs/gpu.md) ran 2.6–17× faster than the CPU
functions on a 1,000,000-node, 5,000,000-arc graph (GTX 1650 against one i7-12700K core, every
run checked against the CPU) and 0.98–2.3× on a 20,000-node graph.

## Scope and limits

Earlier releases listed property bags, parallel edges, negative or floating weights, distributed
storage, multi-process transactions, time windows, historical corrections, incremental library
algorithms, temporal paths, query languages, GPU, GUI and WASM as non-goals. They were scope
decisions, not impossibilities, and 0.4 implements them as opt-in features without changing the
existing contracts (exact integer weights, the acceptance suite, the snapshot format for
attribute-free content) — see the [changelog](CHANGELOG.md) and the
[research survey](docs/research.md#adopted-in-04). 0.5 lifts the read-only query limit and adds
the knowledge-graph features under the same contracts ([research survey](docs/research.md#adopted-in-05)).
What remains deliberately limited:

- **One machine per graph.** Repositories are shared by processes and replicated between
  directories and, through `Repository.serve` and `RemoteRepository`, between machines over HTTP
  (`push`, `fetch`, `pull`, `clone_from`; fast-forward only). A single graph is not sharded across
  machines, so every snapshot must fit one process's memory, and the HTTP server has no TLS of its
  own (across untrusted networks, put [a proxy with TLS](docs/semantics.md#a-proxy-with-tls-in-front-of-a-server)
  in front of it, which clients reach by an `https://` URL, or an SSH tunnel).
- **Weights.** Edge weights stay exact nonnegative 64-bit integers for the incremental indexes;
  fractional and negative costs live in attributes and are read by the 16 real-cost functions.
- **Incremental coverage.** The indexes above, Datalog programs, reasoners, SHACL validators,
  standing queries in Cypher and SPARQL and `local_index` follow versions; the other library functions
  and ontology alignment recompute on the snapshot they are given. An update whose work
  exceeds its [work budget](docs/semantics.md#work-budgets) rebuilds, with the reason recorded.
- **Query languages.** Cypher covers the clauses listed in the [query language](docs/query.md)
  (no `CALL` or temporal types). `MATCH` and `MERGE` [look nodes up](docs/query.md#results-and-errors)
  by their ID, a label or the value, range or prefix of a property, and relationships by their type or another property, in
  indexes that come about by themselves: the first statement that needs one builds it, in a pass over the nodes or the
  relationships. A pattern that starts with other conditions only, such as `n.x + 1 = 7`, tries every node.
  SPARQL opens no connection: `SERVICE` and `LOAD` call
  [functions that you give](docs/sparql.md#other-endpoints-service). It has no entailment regimes (reason with
  [`chronograph.ontology`](docs/ontology.md) and query its `materialize()` snapshot). OWL
  reasoning is the rule-based OWL 2 RL profile, not OWL 2 DL.
- **GPU kernels** cover breadth-first levels, shortest paths, components and PageRank (in `f32`),
  use 32-bit indexes and pay off on large graphs only; everything else runs on the CPU.
- **WebAssembly** is single-threaded and has no repositories (no file system).
- **Version IDs** (`version_id`) are process-local; use `commit_id` for IDs that are stable across
  processes.

See the [FAQ](docs/faq.md) and [stability](docs/stability.md) for support limits.

## Development

```bash
python scripts/verify.py --profile quick   # fmt, clippy -D warnings, tests, example, Python lint
python scripts/verify.py --profile full    # + release tests, property campaign, stress, mutation controls, bench smoke
python scripts/verify.py --profile dist    # wheels per interpreter, installed tests, stubtest, mypy --strict, sdist, Cargo consumer
python scripts/verify.py --profile bench   # smoke + standard benchmarks (long)
```

`--parts lint,tests` runs only these parts of a profile ([all of them](docs/verification.md#profiles)).

PowerShell: replace `python scripts/verify.py` with `python scripts\verify.py`. See
[CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option. Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as
above, without any additional terms or conditions.

The wheels also contain Rust code from the standard library, PyO3 and a few small crates, all
available under MIT OR Apache-2.0, and tables made from the Unicode Character Database, under the
Unicode License v3; their notices are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), which
every wheel and sdist carries.
