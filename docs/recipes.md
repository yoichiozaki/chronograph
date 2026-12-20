# Recipes

Task-oriented examples. Every `python` block on this page runs, in order, in the test suite
(`tests/python/test_docs.py`), so the snippets stay correct. They share this setup:

```python
import chronograph as cg

def road_network() -> cg.Snapshot:
    """A small undirected road network with travel times in minutes."""
    return cg.from_edges(
        [
            ("depot", "north", 4), ("depot", "south", 6), ("north", "harbor", 5),
            ("south", "harbor", 2), ("north", "airport", 9), ("harbor", "airport", 3),
            ("south", "mall", 4), ("mall", "airport", 8),
        ],
        directed=False,
        message="baseline network",
    )

base = road_network()
```

## Rank what-if scenarios against one baseline

Branch once per scenario (`O(1)` each), advance one baseline index into every branch and rank the
scenarios by how much they change the distances. Insertions and cost decreases update
incrementally under either policy; the dynamic policy also repairs closures and slowdowns.

```python
candidates = {
    "new bridge depot-harbor": [("add_edge", "depot", "harbor", 3)],
    "faster north road": [("set_weight", "depot", "north", 2)],
    "harbor closure": [("remove_edge", "north", "harbor"), ("remove_edge", "south", "harbor")],
}
baseline = cg.sssp(base, "depot", policy="dynamic")
total_before = sum(baseline.distances().values())
results = []
for name, edits in candidates.items():
    work = base.branch()
    for op, *args in edits:
        getattr(work, op)(*args)
    scenario = baseline.at(work.commit(name))
    total_after = sum(scenario.distances().values())
    results.append((total_after - total_before, name, scenario.mode, scenario.reachable_count))

results.sort()
assert results[0][1] == "new bridge depot-harbor"         # biggest total saving first
assert all(mode == "incremental" for _, _, mode, _ in results)
for delta, name, mode, reachable in results:
    print(f"{name:26} total distance change {delta:+4d}  ({mode}, {reachable} reachable)")
```

`baseline.diff(scenario)` lists exactly which destinations got closer or farther.

## Keep a live index over a stream of changes

Commit each batch of changes and move the index forward. With `policy="dynamic"` closures and
slowdowns are repaired incrementally; `stats` shows the work done and, for the rare rebuild, why.

```python
live = cg.sssp(base, "depot", policy="dynamic")
feed = [
    [("set_weight", "south", "harbor", 7)],                  # congestion
    [("remove_edge", "north", "airport")],                   # closure
    [("add_edge", "depot", "mall", 3)],                      # new road
    [("set_weight", "south", "harbor", 2)],                  # congestion cleared
]
work = base.branch()
for i, batch in enumerate(feed):
    for op, *args in batch:
        getattr(work, op)(*args)
    live = live.at(work.commit(f"update {i}"))
    fresh = cg.sssp(live.snapshot, "depot")
    assert live.distances() == fresh.distances()              # always exact
    print(i, live.mode, live.stats["scanned_edges"], live.stats["reason"])
```

## Distances to a destination (reverse index)

For "how far is every node from the airport" in a directed graph, index the reversed direction
instead of running one search per origin.

```python
one_way = cg.from_edges([("a", "b", 2), ("b", "airport", 5), ("a", "airport", 9), ("c", "a", 1)])
to_airport = cg.sssp(one_way, "airport", direction="reverse")
assert to_airport.distances() == {"a": 7, "airport": 0, "b": 5, "c": 8}
assert to_airport.path_to("c") == ["c", "a", "b", "airport"]        # in travel order
assert to_airport.tree()["a"] == "b"                                 # next hop towards the airport
```

## Watch connectivity during maintenance

```python
grid = cg.from_edges(
    [(f"r{r}c{c}", f"r{r}c{c + 1}", 1) for r in range(3) for c in range(2)]
    + [(f"r{r}c{c}", f"r{r + 1}c{c}", 1) for r in range(2) for c in range(3)],
    directed=False,
)
watch = cg.connectivity(grid, policy="dynamic")
maintenance = grid.branch()
maintenance.remove_edge("r0c0", "r0c1")                    # redundant link: stays connected
step = watch.at(maintenance.commit("close one link"))
assert (step.mode, step.component_count, step.stats["verified_removals"]) == ("incremental", 1, 1)
maintenance.remove_edges([("r0c0", "r1c0")])               # now r0c0 is cut off
step = step.at(maintenance.commit("close another"))
assert (step.mode, step.component_count) == ("rebuild", 2)
assert ["r0c0"] in step.components()
```

## Combine independent projects with a merge

Two teams branch from the same baseline. `merge` applies the other side's changes since the
common ancestor; changes to the same road that disagree are reported, not overwritten.

```python
team_a = base.branch()
team_a.add_node("stadium")
team_a.add_edge("mall", "stadium", 2)
plan_a = team_a.commit("stadium access")
team_b = base.branch()
team_b.set_weight("depot", "south", 4)
plan_b = team_b.commit("widen depot-south")
combined = cg.merge(plan_a, plan_b, "both projects")
assert combined.parent_id == plan_a.version_id
assert combined.weight("depot", "south") == 4 and combined.has_edge("mall", "stadium")

team_c = base.branch()
team_c.set_weight("depot", "south", 9)
try:
    cg.merge(combined, team_c.commit("narrow depot-south"))
    raise AssertionError("expected a conflict")
except cg.MergeConflictError as exc:
    (conflict,) = exc.conflicts
    assert (conflict.edge, conflict.base, conflict.ours, conflict.theirs) == (("depot", "south"), 6, 4, 9)
```

To resolve a conflict, edit one side (for example accept the other value with `set_weight`),
commit, and merge again.

## Cherry-pick and revert

```python
fix = base.branch()
fix.set_weight("harbor", "airport", 2)
fixed = fix.commit("faster airport access")
release = plan_a.branch()
release.apply_diff(cg.diff(base, fixed))                   # cherry-pick onto another branch
shipped = release.commit("cherry-pick airport fix")
assert shipped.weight("harbor", "airport") == 2

undo = shipped.branch()
undo.apply_diff(cg.diff(fixed, base))                      # revert just that change
assert undo.commit("revert").weight("harbor", "airport") == 3
```

## Audit what changed and where it came from

```python
for version_id, message in shipped.history():
    print(version_id, message)
change = cg.diff(base, shipped)
print("added:", change.added_nodes, change.added_edges)
print("reweighted:", change.weight_changes)
assert base.is_ancestor_of(shipped) and not fixed.is_ancestor_of(shipped)
assert cg.common_ancestor(shipped, fixed) == base.version_id
```

## Save, load and deduplicate versions

The encoding is canonical, so equal content gives equal bytes and a content hash is a stable
deduplication key. Loading starts a new lineage (version IDs are process-local).

```python
import hashlib
import tempfile
from pathlib import Path

with tempfile.TemporaryDirectory() as tmp:
    path = Path(tmp) / "network.chrono"
    cg.save(shipped, path)                                 # atomic replace
    reloaded = cg.load(path)
assert reloaded.edges() == shipped.edges()
again = cg.from_edges(shipped.edges(), directed=False, message=shipped.message)
assert hashlib.sha256(again.to_bytes()).hexdigest() == hashlib.sha256(shipped.to_bytes()).hexdigest()
```

Snapshots also pickle (same encoding), so they can be sent to worker processes; workers get a new
lineage with the same content.

## Evaluate scenarios in parallel threads

Index builds and updates run with the interpreter detached, so a thread pool speeds up scenario
sweeps (also with the GIL; on free-threaded CPython everything runs in parallel). Share snapshots
and indexes; give each thread its own branch.

```python
from concurrent.futures import ThreadPoolExecutor

def evaluate(new_weight: int) -> tuple[int, int]:
    work = base.branch()
    work.set_weight("depot", "north", new_weight)
    paths = baseline.at(work.commit(f"depot-north = {new_weight}"))
    return new_weight, paths.distance_to("airport")

with ThreadPoolExecutor(max_workers=4) as pool:
    sweep = dict(pool.map(evaluate, range(1, 13)))
assert sweep[1] == 9 and sweep[12] == 11                   # min(w + 8, 11) via north or south
```

## Detect cycles in a dependency graph

```python
deps = cg.from_edges([("app", "lib"), ("lib", "core"), ("app", "tests")])
assert cg.topological_sort(deps) == ["app", "lib", "core", "tests"]
broken = deps.branch()
broken.add_edge("core", "app")
try:
    cg.topological_sort(broken.commit("accidental cycle"))
    raise AssertionError("expected a cycle")
except cg.NotAcyclicError as exc:
    assert exc.cycle[0] == exc.cycle[-1]
    print("cycle:", " -> ".join(exc.cycle))
```

## Design a cheapest backbone

```python
backbone = cg.minimum_spanning_forest(base)
assert sum(w for _, _, w in backbone) == 18
assert len(backbone) == base.node_count - 1                # connected: a spanning tree
```

## Work with NetworkX

Convert in either direction; use Chronograph for versioning and incremental indexes and NetworkX
for algorithms Chronograph does not provide.

```python
import networkx as nx

city = nx.grid_2d_graph(4, 4)
for u, v in city.edges:
    city.edges[u, v]["weight"] = 1 + (u[0] * 3 + v[1]) % 4
snap = cg.from_networkx(city, node_id=lambda n: f"{n[0]}-{n[1]}", message="from networkx")
paths = cg.sssp(snap, "0-0")
expected = nx.single_source_dijkstra_path_length(city, (0, 0))
assert all(paths.distance_to(f"{r}-{c}") == d for (r, c), d in expected.items())
back = cg.to_networkx(snap)
assert nx.is_connected(back) and back.number_of_edges() == city.number_of_edges()
```
