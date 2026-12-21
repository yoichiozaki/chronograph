# Chronograph

Versioned graph computation for "what if" questions. Build a weighted graph, freeze immutable
versions, branch cheaply from any version, compare and merge versions, and keep shortest-path,
connectivity, strong-component, triangle, k-core and maximum-flow indexes up to date
**incrementally** as branches add, remove or reweight links. A Rust core with Python bindings; no
service, credentials or network needed.

> **Status: 0.3, unreleased.** Not published to PyPI or crates.io yet (install from a locally built
> wheel); the registry names will be `chronograph-vg` (PyPI) and `chronograph-core` (crates.io).
> Licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE), at your option.
> Verified platforms and evidence: [`STATUS.md`](STATUS.md). Documentation and a demo:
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

## What you get

| | |
|---|---|
| Graphs | Directed or undirected simple graphs, isolated nodes, self-loops, exact integer weights `0..=2**64-1`, string IDs compared byte-wise (no normalization). |
| Versions | `Graph` is a mutable workspace; `commit()` returns an immutable `Snapshot`; `Snapshot.branch()` starts an independent workspace in O(1). History, ancestry and common-ancestor queries. |
| Diffs and merges | `diff(a, b)` between any two versions of a lineage (net added/removed nodes and edges and weight changes); three-way `merge(ours, theirs)` and `Graph.apply_diff` (cherry-pick, revert) with every conflict reported and nothing changed on failure; change-set algebra (`inverse`, checked composition `then`), `diff_by_content` across lineages, SHA-256 `content_digest`, per-node and per-edge histories. |
| Incremental indexes | Persistent shortest paths (`sssp`, from a source or, reversed, to a target), connectivity (undirected or weak), strongly connected components with exact reachability, triangle counts and clustering, core numbers (k-cores) and maximum flow with the canonical minimum cut, all moving to descendant versions with `at()`. The default *conservative* policy updates incrementally on insertions (and cost decreases) and rebuilds otherwise; the *dynamic* policy also repairs removals. Results always equal a fresh build; `stats` record the work and every rebuild reason. |
| Algorithm library | [`chronograph.algorithms`](docs/library.md): more than 300 static algorithms in the spirit of NetworkX on any snapshot — paths, distances, components, centralities, clustering, communities (Louvain, Leiden, label propagation, ...), matchings, flows and cuts, cliques, coloring, isomorphism and Weisfeiler–Lehman hashing, spectral measures, planarity, chordal graphs and tree decompositions, traveling salesman tours, random walks and personalized PageRank, layouts, operators — plus [`chronograph.generators`](docs/library.md#generators) (40 classic, named and seeded random graphs). Deterministic (ties by ID, explicit seeds) and checked against NetworkX's pure-Python implementations, brute force and exact linear algebra. |
| Persistence and interop | Canonical, versioned, checksummed [snapshot format](docs/format.md); atomic `save`/`load`; pickling; `from_edges`, `from_networkx`, `to_networkx`. |
| Python | Typed (`py.typed`, stubs verified with `mypy.stubtest`), exception classes that also subclass the built-ins, GIL released during native work, thread-safe workspaces; CPython 3.11–3.15 and free-threaded 3.14t/3.15t. |
| Rust | `chronograph-core` crate: the same API plus `IncrementalAlgorithm` / `Index` to add your own versioned algorithms without touching storage. |

Commit order is discrete version history, **not** real-world time; paths are computed inside one
version and never across snapshots.

**See it at scale:** the [Resilience Lab](docs/resilience-lab.md) assesses a synthetic national
supply network against 2,000 simulated disasters (one branch each), replays two years of network
changes and plans investments with three-way merges —
[interactive page](https://yoichiozaki.github.io/chronograph/demo/resilience/).

Read next: [Python API](docs/python-api.md) · [algorithm library](docs/library.md) ·
[recipes](docs/recipes.md) · [semantics](docs/semantics.md) ·
[algorithms and complexity](docs/algorithms.md) ·
[snapshot format](docs/format.md) · [extension API](docs/extension.md) ·
[performance](docs/performance.md) · [research survey](docs/research.md) ·
[verification](docs/verification.md) ·
[stability and support](docs/stability.md) · [FAQ](docs/faq.md) ·
[decision log](docs/decisions.md) · [changelog](CHANGELOG.md).

## Install locally (five minutes)

Requirements: Rust (the repository pins 1.100.1 in `rust-toolchain.toml`; `rustup` installs it),
CPython 3.11–3.15 and [uv](https://docs.astral.sh/uv/) (or `pip` + `maturin==1.16.0`).

```bash
git clone https://github.com/yoichiozaki/chronograph && cd chronograph
uv build --wheel --out-dir dist                     # isolated build with maturin 1.16.0
uv venv .venv && uv pip install --python .venv dist/chronograph_vg-0.3.0-*.whl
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
stopwatch library); the import name is `chronograph`. Do not install that unrelated package in the
same environment: both provide the top-level module `chronograph`.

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
adjacency copy. The losses are just as real: when an edit improves almost every distance the
incremental update is up to 1.23× *slower* than a fresh build, a deletion that detaches most of the
graph costs 12% more than a rebuild under the dynamic policy (and deletions gain nothing under the
default policy), a fresh Dijkstra over the persistent structure is about 1.5× slower than over plain
arrays (cheap branching roughly offsets that per scenario), and ingesting a directed graph costs
8–12× more than building adjacency arrays (16–17× at 1M vertices) — recovered after 5–11 what-if
scenarios. Through Python, one branch-edit-query cycle took 0.15 ms incrementally and 10.3 ms with a
fresh index, against 443 ms for NetworkX copy + Dijkstra on the same plans. The 0.3 analytics
indexes on the same graph size with 30-edit branches: triangles 177–957× and core numbers
17.6–88.8× faster than a fresh build in every cell, maximum-flow insertions proved by cut reuse in
9–19 µs (up to 38,578×), strong components 482–713× for insertions on three workloads and
2.4–850× for deletions on four — and 0.64–0.89× in the four measured cells where incremental work
does not pay (cycles closed through much of the graph, a ring cut, a flow connecting previously
disconnected terminals).

## Non-goals

Property bags, parallel edges, negative or floating weights, distributed storage, multi-process
transactions, time windows, arbitrary historical corrections, incremental versions of the
[algorithm library](docs/library.md) (it recomputes on one snapshot per call; only the indexes
above follow versions), temporal (time-respecting) paths, graph query languages, GPU, GUI and
WASM. The
[research survey](docs/research.md) explains what was deferred and why. Version IDs are opaque and process-local;
persistence stores snapshot content, not lineages. See the [FAQ](docs/faq.md) for support limits.

## Development

```bash
python scripts/verify.py --profile quick   # fmt, clippy -D warnings, tests, example, Python lint
python scripts/verify.py --profile full    # + release tests, property campaign, stress, mutation controls, bench smoke
python scripts/verify.py --profile dist    # wheels per interpreter, installed tests, stubtest, mypy --strict, sdist, Cargo consumer
python scripts/verify.py --profile bench   # smoke + standard benchmarks (long)
```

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

The wheels also contain Rust code from the standard library, PyO3 and three small crates, all
available under MIT OR Apache-2.0; their notices are in
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), which every wheel and sdist carries.
