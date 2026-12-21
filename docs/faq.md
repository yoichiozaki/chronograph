# FAQ and troubleshooting

## Concepts

**Is a path computed across snapshots a time-respecting path?** No. Every query runs inside one
version. Commit order is discrete version history, not event time; Chronograph has no notion of
timestamps or temporal paths.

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

**Is the incremental result always identical to a fresh build?** Distances are always identical.
When several shortest paths have the same cost, an incremental update may keep a different (valid)
witness than a fresh build. The same sequence of versions always produces the same witnesses, on
every platform.

**Which analytics are incremental, and which are batch computations?** Shortest paths,
connectivity, strong components, triangles, core numbers and maximum flow are persistent indexes
that move to descendant versions with `at()`; their results always equal a fresh build. Bridges,
articulation points, dominator trees, spanning forests, topological orders, PageRank and label
propagation are computed per snapshot (deterministic, but recomputed for each version). Exact
incremental PageRank or community detection is not offered: the known dynamic algorithms are
approximate or order-dependent; see the [research survey](research.md).

**Why does `stats["reason"]` mention a budget?** Each incremental update counts the adjacency
entries it examines. When that work would cost more than a fresh build — for example an insertion
that closes a cycle through most of the graph, or removals whose bypass searches cross hubs — the
index stops and rebuilds instead. Budgets only change speed, never results; the adverse cases are
measured in [performance](performance.md#analytics-indexes-03).

**What is `reused_cut` in max-flow stats?** When an update only inserts edges or raises
capacities, the index first searches from the new residual arcs leaving the previous minimum cut.
If that search cannot reach the sink, the flow is still maximum and no search from the source is
needed: `reused_cut` is `True`.

**Can I move an index to a sibling or an ancestor?** No (`LineageError`). Keep the index of the
common ancestor (`common_ancestor(a, b)` tells you which version that is) and call `at()` from
there, or build a new index. To bring a sibling's changes into your branch, `merge` it.

**How do I combine two branches?** `merge(ours, theirs)` creates a new commit on `ours` with the
changes `theirs` made since their common ancestor. Conflicting changes raise `MergeConflictError`
with every conflict listed; resolve them on one side and merge again. See
[recipes](recipes.md#combine-independent-projects-with-a-merge).

**How do I undo or cherry-pick a commit?** `g.apply_diff(diff(commit, parent))` reverts a commit's
changes on any workspace `g`; `g.apply_diff(diff(parent, commit))` cherry-picks them. Both detect
conflicts like a merge.

**Why is `version_id` a string like `"3:17"`?** It is opaque: a process-local lineage counter and a
per-lineage commit sequence. It is unique within the lineage, never reused while the lineage lives,
not derived from time and not stable across processes. Do not parse or persist it; persist
`snapshot.commit_id` instead, a content-addressed ID of the version and its whole history that is
equal in every process ([repositories](semantics.md#repositories)).

**Can I store snapshots on disk?** Yes: `snapshot.to_bytes()` / `Snapshot.from_bytes(data)`,
`save(snapshot, path)` / `load(path)`, or `pickle`. The [format](format.md) is canonical and
versioned. Only the content and the commit message are stored; a loaded snapshot starts a new
lineage (version IDs, history and indexes are not persisted, so rebuild indexes after loading).
To keep whole histories — and share them between processes and machines — store versions in a
`Repository` (`store`, `publish`, `checkout`, `push`, `fetch`, `pull`, `clone_to`).

**How do two machines share a repository?** One serves it — from a shell,
`CHRONOGRAPH_TOKEN=secret python -m chronograph serve /data/graphs --host 0.0.0.0 --port 9000`, or
`repo.serve(host="0.0.0.0", port=9000, token=secret)` in Python — and the others use
`cg.RemoteRepository("http://server:9000", token=secret)` with `clone_from`, `push`, `fetch` and
`pull` ([replication over HTTP](semantics.md#replication-over-http)). The protocol has no TLS:
across untrusted networks, keep the server on the loopback and reach it through an SSH tunnel or
a TLS-terminating reverse proxy.

**How much memory does a retained branch cost?** Roughly the copied trie paths and rebuilt
buckets of the nodes it edited plus the label paths an index changed — see
[performance](performance.md) for measured bytes per retained sibling. A snapshot also keeps the
delta chain back to the root and the lineage's symbol table alive. To cut a very long history,
serialize the latest snapshot and load it (a new lineage with the same content).

**What happens to IDs created in a branch that I drop?** Their interned names stay in the lineage's
symbol table until every object of that lineage is dropped.

**Can I use Chronograph in a commercial product?** Yes: it is licensed under MIT OR Apache-2.0, at
your option. Keep the license notice, and when you redistribute the wheels keep
`THIRD-PARTY-NOTICES.txt` (it is in each wheel's `.dist-info/licenses/`). Note that 0.3 is an
unreleased alpha (see [stability](stability.md#release-status-and-licensing)).

**`pip install chronograph` installs something else.** The PyPI project `chronograph` is an
unrelated stopwatch library; this project's distribution is `chronograph-vg` (once published; build
a wheel locally until then). Both provide the top-level module `chronograph`, so never install them
in the same environment.

## Python usage

**`TypeError` when passing a number as an ID or a float as a weight.** IDs must be `str` and weights
must be `int` (not `bool`). Negative weights raise `InvalidWeightError` (a `ValueError`), weights
above `2**64 - 1` raise `LimitExceededError` (an `OverflowError`). `from_networkx(g,
node_id=str)` converts non-string NetworkX node labels.

**Which exception should I catch?** Every error for an invalid operation is a `ChronographError`
and also the matching built-in: missing nodes or edges are `NodeNotFoundError` / `EdgeNotFoundError`
(`KeyError`, with the ID or `(u, v)` in `args[0]`); invalid values, duplicates, invalid version
relationships and conflicts derive from `InvalidValueError` (`ValueError`). See the
[error table](python-api.md#errors).

**Is a `Graph` thread-safe?** Yes: calls on one `Graph` from several threads are serialized, and
each call is atomic. Snapshots, indexes and diffs are immutable and safe to share. For parallel
editing, give each thread its own `branch()` and combine the results with `merge`. Long native
work runs with the interpreter detached; free-threaded CPython (3.14t, 3.15t) is supported.

**Large imports are slow or use a lot of memory.** Use `add_nodes` / `add_edges` (or
`from_edges`) with an iterable instead of one call per edge (one native call per batch). Each batch
is materialized in memory before it is applied atomically, so pass bounded chunks (for example
1,000,000 edges per call) for very large imports.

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
aarch64), Windows (x86_64) and macOS (arm64); see [stability](stability.md#supported-platforms)
for the wheel families. PyPy and CPython ≤ 3.10 are not supported.
