# Python API reference

```python
import chronograph as cg
```

Everything below is importable from `chronograph`. Type information ships with the package
(`py.typed`, stubs for the native module), and `mypy --strict` checks the examples and tests
against the installed wheel. Behaviour is specified in [semantics](semantics.md); this page lists
the members. Every code block on this page runs in the test suite (`tests/python/test_docs.py`).

## Building and editing: `Graph`

`Graph(directed=True)` starts a new lineage with an empty workspace. `Snapshot.branch()` starts a
workspace at an existing version.

```python
g = cg.Graph(directed=True)
g.add_node("Tokyo")
g.add_nodes(["Nagoya", "Osaka", "Fukuoka"])          # atomic batch
g.add_edge("Tokyo", "Nagoya", 3)                     # weight defaults to 1
g.add_edges([("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9), ("Osaka", "Fukuoka", 4)])
assert (len(g), g.edge_count, "Osaka" in g, g.uncommitted) == (4, 4, True, True)
base = g.commit("baseline")
assert (g.parent_id, g.uncommitted) == (base.version_id, False)
```

| Member | Description |
|---|---|
| `directed`, `node_count`, `edge_count`, `parent_id`, `uncommitted` | Properties of the working state. |
| `add_node(id)`, `remove_node(id)` | Single node edits (removal drops incident edges). |
| `add_edge(u, v, weight=1)`, `remove_edge(u, v)`, `set_weight(u, v, weight)` | Single edge edits. |
| `add_nodes(ids)`, `remove_nodes(ids)` | Atomic batches of node IDs. |
| `add_edges(triples)`, `set_weights(triples)` | Atomic batches of `(u, v, weight)`. |
| `remove_edges(pairs)` | Atomic batch of `(u, v)`. |
| `apply_diff(diff)` | Replays a change set with three-way conflict detection (see below). |
| `has_node(id)`, `has_edge(u, v)`, `weight(u, v)`, `len(g)`, `id in g` | Reads of the working state. |
| `commit(message="")` | Freezes the working state into a new `Snapshot` (also when nothing changed). |

Batches consume the iterable first, validate everything and then apply all or nothing; the error
raised is the first problem in input order. Pass very large imports in bounded chunks (for
example 1,000,000 edges per call).

## Reading versions: `Snapshot`

```python
assert base.nodes() == ["Fukuoka", "Nagoya", "Osaka", "Tokyo"]
assert base.edges()[0] == ("Nagoya", "Osaka", 2)
assert base.neighbors("Tokyo") == [("Nagoya", 3), ("Osaka", 9)]
assert base.predecessors("Osaka") == [("Nagoya", 2), ("Tokyo", 9)]
assert (base.out_degree("Tokyo"), base.in_degree("Osaka")) == (2, 2)
assert list(base) == base.nodes() and len(base) == 4 and base.weight("Tokyo", "Osaka") == 9
```

| Member | Description |
|---|---|
| `version_id`, `parent_id`, `message`, `directed`, `node_count`, `edge_count`, `depth` | Version metadata and sizes. |
| `has_node`, `has_edge`, `weight`, `nodes()`, `edges()`, `neighbors(u)`, `predecessors(u)`, `out_degree(u)`, `in_degree(u)` | Reads; lists are sorted by ID. |
| `len(s)`, `id in s`, `iter(s)` | Node count, membership, sorted node IDs. |
| `branch()` | New independent `Graph` workspace at this version, `O(1)`. |
| `history()` | `[(version_id, message), …]` from the root, oldest first. |
| `is_ancestor_of(other)` | `True` for the same version or an ancestor. |
| `to_bytes()`, `Snapshot.from_bytes(data)` | Canonical serialization ([format](format.md)); loading starts a new lineage. |
| `==`, `hash()` | Version identity (not content equality; compare `to_bytes()` for content). |

## Comparing versions: `diff`

```python
express = base.branch()
express.add_edge("Tokyo", "Fukuoka", 6)
fast = express.commit("new link")
outage = base.branch()
outage.remove_edge("Nagoya", "Osaka")
slow = outage.commit("closure")

d = cg.diff(fast, slow)                  # siblings compare directly
assert d.added_edges == []
assert d.removed_edges == [("Nagoya", "Osaka", 2), ("Tokyo", "Fukuoka", 6)]
assert len(d) == 2 and not d.is_empty
assert cg.common_ancestor(fast, slow) == base.version_id
assert [message for _, message in slow.history()] == ["baseline", "closure"]
```

`Diff` members: `added_nodes`, `removed_nodes`, `added_edges`, `removed_edges`,
`weight_changes` (`(u, v, old, new)`), `is_empty`, `len()`, `==`. `Diff(...)` builds a change set
from explicit lists; diffs pickle.

## Merging: `merge`, `apply_diff`, `diff_since_common_ancestor`

```python
left = base.branch()
left.set_weight("Tokyo", "Nagoya", 1)
right = base.branch()
right.add_node("Kyoto")
right.add_edge("Osaka", "Kyoto", 1)
merged = cg.merge(left.commit("faster"), right.commit("extension"), "combine")
assert merged.weight("Tokyo", "Nagoya") == 1 and merged.has_edge("Osaka", "Kyoto")

conflicting = base.branch()
conflicting.set_weight("Tokyo", "Nagoya", 7)
try:
    cg.merge(merged, conflicting.commit("other change"))
    raise AssertionError("expected a merge conflict")
except cg.MergeConflictError as exc:
    assert exc.conflicts == [cg.Conflict(kind="edge", edge=("Tokyo", "Nagoya"), base=3, ours=1, theirs=7)]

picked = base.branch()
picked.apply_diff(cg.diff(base, fast))          # cherry-pick the new link
assert picked.commit("picked").weight("Tokyo", "Fukuoka") == 6
```

`Conflict.kind` is `"edge"` (both sides changed the edge differently: `base`, `ours`, `theirs`
weights, `None` = absent), `"node_in_use"` (the change removes `node` but other `edges` still use
it) or `"missing_endpoint"` (the change needs `node`, which would not exist, for `edge`).

## Shortest paths: `sssp` and `Paths`

```python
paths = cg.sssp(base, "Tokyo")                                 # conservative policy
assert paths.distance_to("Fukuoka") == 9
assert paths.path_to("Fukuoka") == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
assert paths.at(fast).mode == "incremental"                    # insertion: incremental
assert paths.at(slow).mode == "rebuild"                        # removal: rebuild with a reason
assert paths.diff(paths.at(slow)) == {"Osaka": (5, 9), "Fukuoka": (9, 13)}

live = cg.sssp(base, "Tokyo", policy="dynamic")
repaired = live.at(slow)
assert (repaired.mode, repaired.distance_to("Fukuoka")) == ("incremental", 13)
assert repaired.stats["invalidated_labels"] == 2

towards = cg.sssp(base, "Fukuoka", direction="reverse")         # distances *to* Fukuoka
assert towards.distances() == {"Fukuoka": 0, "Nagoya": 6, "Osaka": 4, "Tokyo": 9}
assert towards.path_to("Tokyo") == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
assert paths.tree() == {"Fukuoka": "Osaka", "Nagoya": "Tokyo", "Osaka": "Nagoya"}
```

| Member | Description |
|---|---|
| `source`, `direction`, `policy`, `version_id`, `snapshot`, `mode`, `reachable_count` | Index metadata. |
| `stats` | Work counters of the operation that produced this index (new dict each time). |
| `distance_to(node)`, `path_to(node)` | Exact distance (`int` or `None`) and one witness path. |
| `distances()`, `tree()` | All finite distances; the shortest-path tree as `{node: predecessor}`. |
| `at(target)` | Index for a descendant version (incremental or rebuild, see `mode`). |
| `diff(other)` | `{node: (old, new)}` for changed distances (same root, direction and lineage). |
| `with_policy(policy)` | Same index, other policy for future `at` calls (`O(1)`). |

`policy` is `"conservative"` (default: insertions and cost decreases are incremental, anything
else rebuilds) or `"dynamic"` (removals and cost increases are repaired too).
`shortest_path(snapshot, source, target)` answers a single pair without building an index.

## Connectivity and structure

```python
u = cg.from_edges([("a", "b"), ("b", "c"), ("d", "e")], directed=False)
comps = cg.connectivity(u, policy="dynamic")
assert comps.components() == [["a", "b", "c"], ["d", "e"]]
assert (comps.component_count, comps.component_size("a"), comps.connected("a", "c")) == (2, 3, True)
assert cg.connectivity(base, weak=True).component_count == 1    # directed graphs: weak only

assert cg.strongly_connected_components(base) == [["Fukuoka"], ["Nagoya"], ["Osaka"], ["Tokyo"]]
assert cg.topological_sort(base) == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
assert cg.minimum_spanning_forest(u) == [("a", "b", 1), ("b", "c", 1), ("d", "e", 1)]
assert cg.bfs(base, "Tokyo") == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
assert cg.dfs(base, "Tokyo") == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
```

`Components` members: `connected(u, v)`, `component_size(u)`, `components()`, `component_count`,
`weak`, `policy`, `mode`, `stats`, `version_id`, `snapshot`, `at(target)`, `with_policy(policy)`.

## Persistence and interoperability

```python
import pickle
import tempfile
from pathlib import Path

data = base.to_bytes()
restored = cg.Snapshot.from_bytes(data)
assert restored.edges() == base.edges() and restored.message == "baseline"
assert pickle.loads(pickle.dumps(base)).to_bytes() == data      # same canonical bytes

with tempfile.TemporaryDirectory() as tmp:
    target = Path(tmp) / "network.chrono"
    cg.save(base, target)                                       # atomic write
    assert cg.load(target).to_bytes() == data

snap = cg.from_edges([("x", "y", 2), ("y", "z")], nodes=["lonely"], message="import")
assert snap.edges() == [("x", "y", 2), ("y", "z", 1)] and "lonely" in snap
```

With NetworkX installed, `cg.from_networkx(nx_graph, weight="weight", node_id=None)` and
`cg.to_networkx(snapshot, weight="weight")` convert in both directions (integer weights; multigraphs
are rejected; `node_id=str` converts non-string node labels).

## Errors

All errors raised for invalid operations derive from `cg.ChronographError` **and** from the
matching built-in exception:

| Class | Built-in base | Raised for | Details |
|---|---|---|---|
| `NotFoundError` | `KeyError` | base of the two below | |
| `NodeNotFoundError` | `KeyError` | unknown node | `.node`, `args[0]` |
| `EdgeNotFoundError` | `KeyError` | unknown edge | `.edge`, `args[0]` |
| `InvalidValueError` | `ValueError` | base of the classes below; invalid `policy` / `direction` | |
| `InvalidNodeIdError` | `ValueError` | empty node ID | |
| `InvalidWeightError` | `ValueError` | negative weight | |
| `NodeExistsError`, `EdgeExistsError` | `ValueError` | adding an existing node / edge | `.node` / `.edge` |
| `DuplicateNodeError`, `DuplicateEdgeError` | `ValueError` | repeated element in a batch or change set | `.node` / `.edge` |
| `LineageError` | `ValueError` | unrelated lineages; `at` to an ancestor or sibling | |
| `SourceMissingError` | `ValueError` | `at` to a version without the index root | `.node` |
| `IndexMismatchError` | `ValueError` | `Paths.diff` with another root or direction | |
| `GraphKindError` | `ValueError` | operation defined only for the other graph kind | |
| `NotAcyclicError` | `ValueError` | cycle in `topological_sort` | `.cycle` |
| `SnapshotFormatError` | `ValueError` | invalid serialized data | |
| `MergeConflictError` | `ValueError` | conflicting change set or merge | `.conflicts` |
| `LimitExceededError` | `OverflowError` | weight above `2**64 - 1`, distance or size overflow, too many IDs | |

Wrong argument types raise the built-in `TypeError`. A failed call never changes anything.

```python
try:
    base.weight("Tokyo", "Kyoto")
    raise AssertionError("expected NodeNotFoundError")
except cg.NodeNotFoundError as exc:
    assert exc.node == "Kyoto" and isinstance(exc, KeyError)
```

## Typing

The stubs describe every member precisely; literal types are available for static checking:

```python
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from chronograph._native import Direction, Mode, PathsStats, Policy
```

`examples/typed_consumer.py` is checked with `mypy --strict` against the installed wheel in CI,
and `mypy.stubtest` compares the stubs with the compiled module.

## Threads and the GIL

Snapshots, indexes and diffs are immutable and shareable. Calls on one `Graph` from several
threads are serialized by an internal lock. Long native work runs with the interpreter detached,
so other Python threads keep running. The extension supports free-threaded CPython (3.14t, 3.15t)
without re-enabling the GIL. See [semantics](semantics.md#threads).
