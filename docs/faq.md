# FAQ and troubleshooting

## Concepts

**Can't I do this with NetworkX, igraph, Neo4j, Git or a triple store?** Yes, most of it, and
[Compared with other tools](alternatives.md) shows how, job by job: what is hard about it there, what Chronograph
does instead, and what you gain, measured with the tools themselves. If your graph does not change, you do not need
Chronograph.

**What are other tools better at?** Graphs larger than memory, clusters, SQL, full-text and vector search, OWL 2 DL,
large integer programs, drawing, and age: [a list with names](alternatives.md#what-others-do-better).

**Is a path computed across snapshots a time-respecting path?** No. Every query and algorithm runs
inside one version, and commit order is version history, not event time. Chronograph has two
separate notions of time: optional commit timestamps order the versions themselves
(`commit(message, timestamp=t)`, `snapshot.timestamp`, `timeline()`, `as_of(t)`; see
[timestamps and time travel](semantics.md#timestamps-and-time-travel)), while time-respecting
paths read contact times from the `time` (and `duration`) edge attributes of one version:
`earliest_arrival_times`, `earliest_arrival_path`, `earliest_arrival_legs`, `latest_departure_times`,
`fastest_temporal_durations`, `shortest_temporal_distances` and `time_window` in
`chronograph.algorithms` ([temporal paths](library.md#temporal-paths-and-time-windows)).

**Why did `at()` rebuild?** `stats["reason"]` says why. With the default
`policy="conservative"`, some commit between the index version and the target removed a node or an
edge or raised a weight (checked per commit, so raising a weight and lowering it back in the next
commit still rebuilds; net-zero edits within a single commit do not). Build the index with
`policy="dynamic"` (or switch an existing one with `with_policy("dynamic")`) to repair removals
and cost increases incrementally. A dynamic index still rebuilds when more than half of the
reachable distances depend on the removed or more expensive arcs, and a dynamic connectivity index
rebuilds when a removal really splits a component.

**Which policy should I use?** `"dynamic"` for workloads with closures, slowdowns and deletions
(live feeds, maintenance planning); `"conservative"` when changes are mostly insertions and cost
decreases, or when you want the strictly per-commit 0.1 behaviour. Both always return exact
distances.

**Is the incremental result always identical to a fresh build?** For the persistent indexes, yes:
distances, components, counts, core numbers, flows, forests and dominator trees always equal a
fresh build (`pagerank_index` instead stays within its stated error bound of the exact scores).
When several shortest paths have the same cost, an incremental update may keep a different (valid)
witness than a fresh build. The same sequence of versions always produces the same witnesses, on
every platform.

**Which analytics are incremental, and which are batch computations?** Shortest paths,
connectivity, strong components, triangles, core numbers, maximum flow, minimum spanning forests and
dominator trees are persistent indexes that move to descendant versions with `at()`; so are
[Datalog](datalog.md) programs, [reasoners](ontology.md), [SHACL validators](shacl.md) and
standing queries in [Cypher](standing-queries.md) and [SPARQL](sparql.md#standing-queries).
Their results always equal a fresh build. `pagerank_index`
keeps PageRank within a guaranteed L1 error bound (`tolerance`) of the exact scores, and
`local_index` keeps any node-local function current by recomputing it only near the changes; both
move to any version of the lineage
([incremental measures](semantics.md#incremental-pagerank-and-local-measures)). Bridges,
articulation points, maximum spanning forests, topological orders, the static
`minimum_spanning_forest`, `dominator_tree` and `pagerank`, label propagation and the rest of the
algorithm library are computed per snapshot (deterministic, but recomputed for each version). Exact
incremental PageRank and incremental community detection are not offered: the known dynamic
algorithms are approximate or order-dependent; see the [research survey](research.md).

So `minimum_spanning_forest` computes the forest of one version, and the index `spanning_forest`
keeps the same forest current from version to version. Its default policy rebuilds after any
removal or higher weight; `policy="dynamic"` repairs the forest instead, and rebuilds with a reason
when an update exceeds its [work budget](semantics.md#work-budgets)
([rules](semantics.md#analytics-indexes)).

```python
import chronograph as cg

roads = cg.from_edges([("a", "b", 5), ("a", "c", 9), ("b", "c", 4)], directed=False)
forest = cg.spanning_forest(roads, policy="dynamic")
plan = roads.branch()
plan.set_weight("a", "c", 1)                      # an edge outside the forest gets cheaper
cheaper = plan.commit("widen a-c")
moved = forest.at(cheaper)
assert moved.mode == "incremental"
assert moved.edges() == cg.minimum_spanning_forest(cheaper) == [("a", "c", 1), ("b", "c", 4)]
```

**Why does `stats["reason"]` mention a budget?** Each incremental update counts the adjacency
entries it examines. When that work would cost more than a fresh build — for example an insertion
that closes a cycle through most of the graph, or a removal that no local certificate repair covers
and whose bypass search would cross most of the graph — the index stops and rebuilds instead.
Budgets only change speed, never results; the adverse cases are measured in
[performance](performance.md#analytics-indexes-03). Datalog indexes and reasoners estimate instead,
while they undo what a version loses, whether that will [cost more](datalog.md#when-an-update-gives-up)
than a fresh evaluation.

**What is `reused_cut` in max-flow stats?** When an update only inserts edges or raises
capacities, the index first searches from the new residual arcs leaving the previous minimum cut.
If that search cannot reach the sink, the flow is still maximum and no search from the source is
needed: `reused_cut` is `True`. When the previous flow is 0 and the search does reach the sink (or
spends its small budget), there is no flow to continue from: the index solves from zero and
reports a rebuild with that reason.

**Can I move an index to a sibling or an ancestor?** It depends on the index. The persistent
indexes (`sssp`, `connectivity`, `strong_components`, `triangles`, `core_numbers`, `max_flow`,
`spanning_forest`, `dominators`, `datalog`, `standing_query`, `sparql.standing_query`, `ontology.reasoner`,
`shacl.validator`) move only to the same version or a descendant; a sibling or an ancestor raises
`LineageError`. Keep the index of the common ancestor (`common_ancestor(a, b)` tells you which
version that is) and call `at()` from there, or build a new index. `pagerank_index` and
`local_index` move to any version of the same lineage, siblings and ancestors included. To bring a
sibling's changes into your branch, `merge` it.

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_nodes(["a", "b"])
g.add_edge("a", "b", 1)
root = g.commit("root", timestamp=42)
left, right = root.branch().commit("left"), root.branch().commit("right")
try:
    cg.sssp(left, "a").at(right)                      # persistent indexes move forward only
    raise AssertionError("expected LineageError")
except cg.LineageError:
    pass
ranks = cg.pagerank_index(left)
degree = cg.local_index(left, lambda snapshot, node: len(snapshot.neighbors(node)))
for index in (ranks, degree):
    assert index.at(right).mode == "incremental" and index.at(root).mode == "incremental"
```

**How do I combine two branches?** `merge(ours, theirs)` creates a new commit on `ours` with what
`theirs` has changed since the version that both have in common; `merge_changes(ours, theirs)` shows
it beforehand. Conflicting changes raise `MergeConflictError` with every conflict listed, unless
`resolve=` says what becomes of them. See
[recipes](recipes.md#combine-independent-projects-with-a-merge).

**Can a merge decide conflicts by itself?** Yes: `resolve="ours"` or `"theirs"` lets one side win, and a
function decides about each conflict, or leaves it. That works for `merge`, `apply_diff`, `rebase`, `amend`,
`revert`, and for `publish` and `transaction`, where `"theirs"` means that the last writer wins
([settling conflicts](semantics.md#settling-conflicts)).

**How do I keep broken versions out of a shared branch?** With `check=` of `publish` and `transaction`: a
function that sees each version before it becomes the tip, also after the changes of two writers were put
together ([recipe](recipes.md#guard-a-shared-branch-with-a-check)).

**When did an answer change, and since when has it been like that?** `query_history(snapshot, text)` lists
every row that a query has had along the history, with the versions and times in which it came and went
([recipe](recipes.md#ask-when-something-was-the-case)). `node_history`, `edge_history` and the like tell
that about one element.

**Why does merging two versions of my RDF raise a conflict about a node, or leave one that
`rdf.serialize` refuses?** Because the terms of RDF have no life of their own, and `merge` has to be
told: pass `implied_nodes=True`, also to `rebase`, `revert`, `publish` and the others that combine
changes ([merging versions of RDF](rdf.md#merging-versions)).

**My ontology is a file in Git. What do I gain?** Diffs and merges of what the file says: `python -m
chronograph` is a diff and a merge driver for Turtle, TriG, N-Triples, N-Quads, RDF/XML (`.owl`, `.rdf`) and saved
snapshots (`.chrono`), and shows diffs of JSON-LD. Two branches that add something at the same place are merged, a new
order of the lines is no change, and a merge that would break a SHACL shape is a conflict
([graphs in Git](git.md)).

**Can I merge the same branch more than once?** Yes. The merge commit records what it merged, so
the next merge starts from there and brings only what is new
([semantics](semantics.md#changes-and-merges)).

**I undid a merge, or a commit that came with one. Why does merging the branch again not bring the
change back?** Because undoing it was a change of yours, and the branch has not changed that place
since. To have it after all, undo the undoing: `revert(main, undone.version_id)`.

**How do I undo or cherry-pick a commit?** `g.apply_diff(diff(commit, parent))` reverts a commit's
changes on any workspace `g`; `g.apply_diff(diff(parent, commit))` cherry-picks them. Both detect
conflicts like a merge. To correct a history in place, `revert(snapshot, version_id, message)`,
`amend(snapshot, version_id, changes, message)` and `rebase(snapshot, onto)` append new commits
and keep the original ones ([corrections](semantics.md#corrections-rebase-amend-and-revert));
`revert` also undoes a commit that reached `snapshot` through a merge.

**Why is `version_id` a string like `"3:17"`?** It is opaque: a process-local lineage counter and a
per-lineage commit sequence. It is unique within the lineage, never reused while the lineage lives,
not derived from time and not stable across processes. Do not parse or persist it; persist
`snapshot.commit_id` instead, a content-addressed ID of the version and its whole history that is
equal in every process ([repositories](semantics.md#repositories)).

**Can I store snapshots on disk?** Yes: `snapshot.to_bytes()` / `Snapshot.from_bytes(data)`,
`save(snapshot, path)` / `load(path)`, or `pickle`. The [format](format.md) is canonical and
versioned. It stores the content (nodes, edges, weights and attributes), the commit message and
the optional commit timestamp; a loaded snapshot starts a new lineage (version IDs, history and
indexes are not persisted, so rebuild indexes after loading).
To keep whole histories — and share them between processes and machines — store versions in a
`Repository` (`store`, `publish`, `checkout`, `push`, `fetch`, `pull`, `clone_to`).

```python
restored = cg.Snapshot.from_bytes(root.to_bytes())
assert (restored.timestamp, restored.message) == (42, "root")    # the timestamp is stored
assert restored.content_digest() == root.content_digest() and not restored.is_ancestor_of(left)
```

**How do two machines share a repository?** One serves it — from a shell,
`CHRONOGRAPH_TOKEN=secret python -m chronograph serve /data/graphs --host 0.0.0.0 --port 9000`, or
`repo.serve(host="0.0.0.0", port=9000, token=secret)` in Python — and the others use
`cg.RemoteRepository("http://server:9000", token=secret)` with `clone_from`, `push`, `fetch` and
`pull` ([replication over HTTP](semantics.md#replication-over-http)). The server has no TLS:
across untrusted networks, keep it on the loopback behind
[a proxy with TLS](semantics.md#a-proxy-with-tls-in-front-of-a-server), which the others reach with
`cg.RemoteRepository("https://server", token=secret)`, or use an SSH tunnel.

**Can a server refuse what others push?** Yes: with `repo.serve(check=...)`, or for SHACL shapes with
`python -m chronograph serve REPO --shapes FILE`
([a server that checks what is pushed](semantics.md#a-server-that-checks-what-is-pushed)). With `tokens={name: token}`
the check also knows [who pushes](recipes.md#several-teams-one-server).

**How do I stop the command-line server?** Press Ctrl+C or send SIGTERM. On Windows, Ctrl+Break
also works. The server stops accepting connections and waits up to 30 seconds for requests in
progress to finish, including ref updates. Give it that long before forcing it to exit. Closing
a Windows console starts the same shutdown, but Windows may end the process sooner.

**How much memory does a retained branch cost?** Roughly the copied trie paths and rewritten
adjacency of the nodes it edited (for a node with more than 64 neighbors only the touched blocks of
64 entries and the block list, so hubs stay cheap) plus the label paths an index changed — see
[performance](performance.md) for measured bytes per retained sibling. A snapshot also keeps the
changes of every commit before it and the lineage's symbol table alive.

**How do I bound the memory of a history that never ends?** Go on from
`snapshot.without_history()`: the same content as the root of a history of its own, made in constant
time. The indexes of that version move there with `at` like to any descendant, and the old commits
are freed when nothing from before the cut is alive any more
([rules](semantics.md#endless-histories-without_history)). The lineage keeps the names of all nodes
that it has ever seen; when most of them are gone, `to_bytes` and `from_bytes` start a new lineage
that knows only those that are left, and needs new indexes.

```python
tip = left.without_history()
assert tip.parent_id is None and tip.content_digest() == left.content_digest()
assert cg.sssp(left, "a").at(tip).mode == "incremental"    # the index comes along
```

**What happens to IDs created in a branch that I drop?** Their interned names stay in the lineage's
symbol table until every object of that lineage is dropped. Operations that fail leave no names
there.

**Can I use Chronograph in a commercial product?** Yes: it is licensed under MIT OR Apache-2.0, at
your option. Keep the license notice, and when you redistribute the wheels keep
`THIRD-PARTY-NOTICES.txt` (it is in each wheel's `.dist-info/licenses/`). Note that 0.5 is an
unreleased alpha (see [stability](stability.md#release-status-and-licensing)).

**`pip install chronograph` installs something else.** The PyPI project `chronograph` is an
unrelated stopwatch library; this project's distribution is `chronograph-vg` (once published; build
a wheel locally until then). Both provide the top-level module `chronograph`, so never install them
in the same environment.

## Python usage

**Why does JSON-LD say "loading remote context failed" for a URL that opens in a browser?**
Chronograph never opens a connection. Supply a copy of the context document as text or a
dictionary, keyed by that exact URL in `contexts=`. Include its imports too. A relative URL
needs `base=`. See [offline JSON-LD](rdf.md#json-ld-11).

**`TypeError` when passing a number as an ID or a float as a weight.** IDs must be `str` and weights
must be `int` (not `bool`). Negative weights raise `InvalidWeightError` (a `ValueError`), weights
above `2**64 - 1` raise `LimitExceededError` (an `OverflowError`). `from_networkx(g,
node_id=str)` converts non-string NetworkX node labels.

**Do I have to rewrite my NetworkX code?** No. With Chronograph installed next to NetworkX, 247 functions of
NetworkX run natively when you add `backend="chronograph"` to a call or
[choose the backend for the whole program](networkx.md#settings). The results are those of NetworkX, your own
node objects and the order included. And a snapshot can stand in the place of a graph
([NetworkX backend](networkx.md)).

**Which exception should I catch?** Every error for an invalid operation is a `ChronographError`
and also the matching built-in: missing nodes or edges are `NodeNotFoundError` / `EdgeNotFoundError`
(`KeyError`, with the ID or `(u, v)` in `args[0]`); invalid values, duplicates, invalid version
relationships and conflicts derive from `InvalidValueError` (`ValueError`). See the
[error table](python-api.md#errors).

**Is a `Graph` thread-safe?** Yes: calls on one `Graph` from several threads are serialized, and
each call is atomic. Snapshots, indexes and diffs are immutable and safe to share. For parallel
editing, give each thread its own `branch()` and combine the results with `merge`. Long native
work runs with the interpreter detached; free-threaded CPython (3.14t, 3.15t) is supported.

**How do I stop a call that takes too long?** Ctrl+C stops it in the main thread. Give calls a time
limit with `with cg.cancellation(timeout=10.0):`, or a token that another thread can cancel. Either
way there is no partial result, and nothing has changed, unless Ctrl+C came when the call had just done
its work ([stopping long calls](python-api.md#stopping-long-calls)).

**Large imports are slow or use a lot of memory.** Use `add_nodes` / `add_edges` (or
`from_edges`) with an iterable instead of one call per edge (one native call per batch). Each batch
is materialized in memory before it is applied atomically, so pass bounded chunks (for example
1,000,000 edges per call) for very large imports. If the data is in a table already, `from_arrow`
reads it without a Python object per value.

**How do I load a CSV or Parquet file, a database query or a data frame?** Read it with a library
that makes tables and pass the table on: `cg.from_arrow(pl.read_csv("edges.csv"))`,
`cg.from_arrow(pyarrow.parquet.read_table("edges.parquet"), source="from", target="to")`,
`cg.from_arrow(duckdb.sql("SELECT ..."))`. `cg.to_arrow(snapshot)` leads back
([tables and data frames](python-api.md#tables-and-data-frames)).

**Can I use the algorithms of SciPy, igraph or another library on a version?** Yes. `cg.to_csr(snapshot)`
gives it as arrays in compressed sparse rows without making an object per edge, `cg.to_csr(snapshot).to_scipy()`
as a sparse matrix, and `cg.to_networkx(snapshot)` as a graph of NetworkX
([lines for each library](recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit)).

**`from_arrow` says that a column must hold integers, not double.** Weights are exact integers, and
pandas turns integers into floats as soon as a value is missing. Convert the column to the pandas type
`Int64`, or fill the gaps (`df["weight"].fillna(1).astype("int64")`). Real-valued weights can be an
attribute (`weight=None`), which several algorithms read as costs
([fractional and negative costs](library.md#fractional-and-negative-costs)).

**Which module did I import?** `python -c "import chronograph._native as n; print(n.__file__)"` shows
the extension that was loaded. The distribution name is `chronograph-vg`; an unrelated package
named `chronograph` exists on PyPI.

**`pip` builds from source instead of installing the 3.15 wheel.** The CPython 3.15+ wheel uses the
`abi3t` tag, which needs pip 26.1 or newer (or a current uv). Upgrade the installer, or install the
source distribution with a Rust toolchain available.

## Building

### Windows without Visual Studio C++ build tools

The default Rust host toolchain on Windows (`x86_64-pc-windows-msvc`) needs the "Desktop development
with C++" workload (MSVC linker and Windows SDK); installing it requires administrator rights. A
user-level alternative that this repository uses when MSVC is missing:

```powershell
rustup toolchain install 1.100.1-x86_64-pc-windows-gnu --profile minimal --component rustfmt,clippy
$env:RUSTUP_TOOLCHAIN = "1.100.1-x86_64-pc-windows-gnu"
# MinGW-w64 binutils (dlltool + as) are needed for raw-dylib import libraries (PyO3, getrandom):
$env:PATH = "C:\path\to\mingw64\bin;$env:PATH"
python scripts\verify.py --profile quick   # does all of the above automatically
```

`scripts/verify.py` detects the missing MSVC tools, selects the gnu toolchain and looks for MinGW
binutils in `CHRONOGRAPH_MINGW_BIN` or `~/.choosenim/toolchains/mingw64/bin`. Symptoms without
binutils: `error calling dlltool 'dlltool.exe': program not found` or `dlltool ... CreateProcess`
(no assembler). A harmless warning `corrupt .drectve at end of def file` may appear with older
binutils. The gnu standard library ships no profiler runtime (`error[E0463]: can't find crate for
profiler_builtins`), so line coverage cannot be measured with this toolchain; `verify.py --profile
full` reports that step as UNAVAILABLE and CI measures coverage on Linux.

### The benchmark harness is not part of `cargo test`

`crates/chronograph-bench` is a separate Cargo workspace with its own `Cargo.lock`, so that its
output-only dependency (`serde_json`) never enters the lockfile shipped in the source distribution.
Build or test it with `--manifest-path crates/chronograph-bench/Cargo.toml --target-dir target`;
`scripts/bench.py` and `scripts/verify.py` do this for you.

### `cargo test` fails to link Python symbols

PyO3 0.30 only disables linking to libpython when maturin sets `PYO3_BUILD_EXTENSION_MODULE`, so
plain `cargo test` links normally. The extension crate is excluded from the default workspace
members; build it with `uv build --wheel` or `maturin build`.

### Python version support

GIL-enabled CPython 3.11–3.15 and free-threaded CPython 3.14t and 3.15t, on Linux (x86_64,
aarch64), Windows (x86_64) and macOS (arm64); CI builds and installs each of the three wheel
families on each of these platforms. See [stability](stability.md#supported-platforms) for the
wheel families and the tested interpreters. PyPy and CPython ≤ 3.10 are not supported.
