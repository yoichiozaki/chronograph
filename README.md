# Chronograph

Versioned graph computation for "what if" questions. Build a weighted graph, freeze immutable
versions, branch cheaply from any version, compare versions, and keep shortest-path and
connectivity indexes up to date **incrementally** when a branch only adds links or lowers costs.
A Rust core with Python bindings; no service, files, credentials or network needed.

> **Status: 0.1, unreleased.** Not published to PyPI or crates.io (install from a locally built
> wheel). The license is not decided yet. Verified platforms and evidence:
> [`STATUS.md`](STATUS.md). Documentation and a demo: <https://yoichiozaki.github.io/chronograph/>.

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
slow = paths.at(outage.commit("closure"))       # deletion: a true rebuild, never a stale answer

assert (paths.distance_to("Fukuoka"), fast.distance_to("Fukuoka"), slow.distance_to("Fukuoka")) == (9, 6, 13)
assert (fast.mode, slow.mode) == ("incremental", "rebuild")
assert paths.diff(slow) == {"Osaka": (5, 9), "Fukuoka": (9, 13)}
```

## Install locally (five minutes)

Requirements: Rust (the repository pins 1.100.1 in `rust-toolchain.toml`; `rustup` installs it),
CPython 3.11–3.13 and [uv](https://docs.astral.sh/uv/) (or `pip` + `maturin==1.16.0`).

```bash
git clone https://github.com/yoichiozaki/chronograph && cd chronograph
uv build --wheel --out-dir dist                     # isolated build with maturin 1.16.0
uv venv .venv && uv pip install --python .venv dist/chronograph_vg-0.1.0-*.whl
.venv/bin/python examples/quickstart.py
```

PowerShell (Windows; native commands do not expand `*`, so pass the wheel path explicitly):

```powershell
git clone https://github.com/yoichiozaki/chronograph; cd chronograph
uv build --wheel --out-dir dist
uv venv .venv
uv pip install --python .venv (Get-ChildItem dist\*.whl).FullName
.venv\Scripts\python examples\quickstart.py
```

The distribution is named `chronograph-vg` (the PyPI name `chronograph` belongs to an unrelated
project); the import name is `chronograph`. One abi3 wheel per platform serves CPython 3.11–3.13.
On Windows without the Visual C++ build tools, see [troubleshooting](docs/faq.md#windows-without-visual-studio-c-build-tools).

## Your first branch

[`examples/quickstart.py`](examples/quickstart.py) builds a small road network, branches twice,
advances an index into each branch and diffs the two branches:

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
```

## What you get

| | |
|---|---|
| Graphs | Directed or undirected simple graphs, isolated nodes, self-loops, exact integer weights `0..=2**64-1`, string IDs compared byte-wise (no normalization). |
| Versions | `Graph` is a mutable workspace; `commit()` returns an immutable `Snapshot`; `Snapshot.branch()` starts an independent workspace in O(1). Single parent per commit, no merge. |
| Diffs | `cg.diff(a, b)` between any two versions of a lineage (ancestors, descendants, siblings): added/removed nodes and edges and weight changes, net of intermediate edits. |
| Algorithms | `bfs`, iterative `dfs`, `shortest_path`, persistent `sssp` (Dijkstra) with `at(descendant)`, `diff`, `path_to`; `connectivity` for undirected graphs with `at`. |
| Incremental rules | Insertions, new nodes and non-increasing weights update incrementally; any deletion or weight increase on the way triggers a full rebuild with a recorded `reason`. `stats` expose the work done. |
| Rust | `chronograph-core` crate: the same API plus `IncrementalAlgorithm` / `Index` to add your own versioned algorithms without touching storage. |

Commit order is discrete version history, **not** real-world time; paths are computed inside one
version and never across snapshots.

Read next: [semantics](docs/semantics.md) · [algorithms and complexity](docs/algorithms.md) ·
[extension API](docs/extension.md) · [performance](docs/performance.md) ·
[verification](docs/verification.md) · [FAQ and troubleshooting](docs/faq.md) ·
[decision log](docs/decisions.md) · [changelog](CHANGELOG.md).

## Rust

```rust
use chronograph_core::{Error, Graph, ShortestPaths, UpdateMode};

fn main() -> Result<(), Error> {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"])?;
    g.add_edges([("a", "b", 2), ("b", "c", 2)])?;
    let v1 = g.commit("v1");
    let p = ShortestPaths::build(&v1, "a")?;
    let mut w = v1.branch();
    w.add_edge("a", "c", 1)?;
    let p2 = p.at(&w.commit("shortcut"))?;
    assert_eq!((p2.distance_to("c")?, p2.mode()), (Some(1), UpdateMode::Incremental));
    Ok(())
}
```

Run the Rust version of the Tokyo example: `cargo run -p chronograph-core --example what_if`.

## Performance in one paragraph

Measured, not promised — [docs/performance.md](docs/performance.md) has the methodology, the tables
and the adverse cases. On a 50,000-vertex, 300,000-arc graph (Windows 11, i7-12700K), advancing a
shortest-path index into a branch whose edits improve nothing or at most 1% of the distances was
8.9–223× faster (median, paired) than recomputing on the same branch, and each retained sibling
version cost 0.1–0.7 MiB of live heap versus about 6 MiB for an independent adjacency copy. The
losses are just as real: when an edit improves almost every distance the incremental update is up to
2.3× *slower* than a fresh build, deletions and cost increases fall back to a full rebuild (no
gain), a fresh Dijkstra over the persistent structure is about 1.5× slower than over plain arrays
(cheap branching roughly offsets that per scenario), and ingesting a directed graph costs 15–22×
more (35× at 1M vertices) than building adjacency arrays — recovered after 15–22 what-if scenarios
on most workloads, 218 on one where nearly every edit cascades. Through Python, one
branch-edit-query cycle took 0.17 ms incrementally and 10.5 ms with a fresh index, against 450 ms
for NetworkX copy + Dijkstra on the same plans. A 1,000,000-vertex stretch run is reported
separately.

## Non-goals (0.1)

Property bags, parallel edges, negative or floating weights, all-pairs queries, distributed
storage, multi-process transactions, merges, time windows, arbitrary historical corrections,
PageRank, temporal (time-respecting) paths, GPU, GUI and WASM. Version IDs are opaque, process-local
and not persisted. See the [FAQ](docs/faq.md) for support limits.

## Development

```bash
python scripts/verify.py --profile quick   # fmt, clippy -D warnings, tests, example, Python lint
python scripts/verify.py --profile full    # + release tests, property campaign, stress, mutation controls, bench smoke
python scripts/verify.py --profile dist    # wheel + sdist, fresh-venv installed tests, mypy --strict, external Cargo consumer
python scripts/verify.py --profile bench   # smoke + standard benchmarks (long)
```

PowerShell: replace `python scripts/verify.py` with `python scripts\verify.py`. See
[CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).
