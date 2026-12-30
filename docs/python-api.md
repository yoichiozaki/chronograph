# Python API guide

```python
import chronograph as cg
```

Everything below is importable from `chronograph`, and names for annotations from
`chronograph.typing` ([typing](#typing)). Type information ships with the package
(`py.typed`, stubs for the native module), and `mypy --strict` checks the examples and tests
against the installed wheel. Behaviour is specified in [semantics](semantics.md); this page goes
through the members by subject. The API reference on the documentation site has the signature, types,
defaults and description of every public name:
[chronograph](https://yoichiozaki.github.io/chronograph/docs/reference/chronograph.html),
[algorithms](https://yoichiozaki.github.io/chronograph/docs/reference/algorithms.html),
[generators](https://yoichiozaki.github.io/chronograph/docs/reference/generators.html),
[rdf](https://yoichiozaki.github.io/chronograph/docs/reference/rdf.html),
[sparql](https://yoichiozaki.github.io/chronograph/docs/reference/sparql.html),
[shacl](https://yoichiozaki.github.io/chronograph/docs/reference/shacl.html),
[ontology](https://yoichiozaki.github.io/chronograph/docs/reference/ontology.html) and
[typing](https://yoichiozaki.github.io/chronograph/docs/reference/typing.html). Every code block on
this page runs in the test suite (`tests/python/test_docs.py`).

For caches, `weakref.ref` works with graphs, snapshots, diffs, indexes (including both kinds of
standing query), SHACL shapes and validators, ontology reasoners, local and remote repositories,
repository servers and transactions.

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
| `add_node(id, attrs=None)`, `remove_node(id)` | Single node edits; `attrs` is an optional mapping of [attributes](#attributes) (removal drops incident edges and attributes). |
| `add_edge(u, v, weight=1, attrs=None)`, `remove_edge(u, v)`, `set_weight(u, v, weight)` | Single edge edits. |
| `add_nodes(ids)`, `remove_nodes(ids)` | Atomic batches of node IDs. |
| `add_edges(edges)`, `set_weights(edges)` | Atomic batches of `(u, v, weight)` triples. |
| `remove_edges(edges)` | Atomic batch of `(u, v)` pairs. |
| `set_node_attr(id, key, value)`, `del_node_attr(id, key)`, `update_node_attrs(id, attrs)`, `set_node_attributes(values)`, `node_attrs(id)` | Node attributes: set one, remove one, set several of one node, atomic batch over many nodes (`values` is `{id: attrs}`), read. |
| `set_edge_attr(u, v, key, value)`, `del_edge_attr(u, v, key)`, `update_edge_attrs(u, v, attrs)`, `set_edge_attributes(values)`, `edge_attrs(u, v)` | The same for edges (`values` is `{(u, v): attrs}`). |
| `apply_diff(changes, *, implied_nodes=False, resolve=None)` | Replays a change set with three-way conflict detection ([see below](#merging-merge-merge_changes-merge_bases-apply_diff)). |
| `has_node(id)`, `has_edge(u, v)`, `weight(u, v)`, `len(g)`, `id in g` | Reads of the working state. |
| `commit(message="", *, timestamp=None)` | Freezes the working state into a new `Snapshot` (also when nothing changed); `timestamp` is an optional `int` in `-2**63..=2**63 - 1` that must not be earlier than the parent's time ([time travel](#time-travel-timestamps-ancestor-and-as_of)). |

Batches consume the iterable first, validate everything and then apply all or nothing; the error
raised is the first problem in input order. Pass very large imports in bounded chunks (for
example 1,000,000 edges per call). Arguments can be passed by keyword with the names above:

```python
batch = base.branch()
batch.add_edges(edges=[("Fukuoka", "Tokyo", 12)])
batch.set_weights(edges=[("Fukuoka", "Tokyo", 11)])
batch.remove_edges(edges=[("Fukuoka", "Tokyo")])
batch.apply_diff(changes=cg.Diff(added_nodes=["Kobe"]))
assert batch.commit("batches").nodes() == ["Fukuoka", "Kobe", "Nagoya", "Osaka", "Tokyo"]
```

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
| `nodes(data=True)`, `edges(data=True)` | `(id, attrs)` pairs and `(u, v, weight, attrs)` quadruples. |
| `has_attributes`, `node_attrs(id)`, `node_attr(id, key, default=None)`, `edge_attrs(u, v)`, `edge_attr(u, v, key, default=None)` | [Attribute](#attributes) reads; dicts are new on every call. |
| `len(s)`, `id in s`, `iter(s)` | Node count, membership, sorted node IDs. |
| `branch()` | New independent `Graph` workspace at this version, `O(1)`. |
| `history()` | `[(version_id, message), …]` from the root, oldest first. |
| `timestamp`, `timeline()` | The commit's timestamp (`None` without one); `[(version_id, timestamp, message), …]` from the root. |
| `parent()`, `ancestor(version_id)`, `as_of(timestamp)` | Earlier versions of this history, rebuilt from the deltas ([time travel](#time-travel-timestamps-ancestor-and-as_of)). |
| `without_history()` | The same content as the root of a new history, `O(1)`: bounds the memory of an endless line of commits ([below](#endless-histories-without_history)). |
| `is_ancestor_of(other)` | `True` for the same version or an ancestor. |
| `content_digest()` | SHA-256 (hex) of the canonical content: directedness, nodes, weighted edges, attributes. Equal content gives equal digests in any lineage or process ([format](format.md#content-digest)). |
| `commit_id` | SHA-256 (hex) of this version **and its whole history** (messages, timestamps and changes included); equal histories have equal IDs in every process, and a [repository](#repositories-durable-shared-histories) stores versions under it. |
| `node_history(id)`, `edge_history(u, v)` | Every change of one node, `(version_id, was_present, is_present)`, or edge, `(version_id, old_weight, new_weight)` with `None` for absent, from the root to this version, oldest first. |
| `node_attr_history(id, key)`, `edge_attr_history(u, v, key)` | Every change of one attribute, `(version_id, old, new)` with `None` for not set. |
| `to_bytes()`, `Snapshot.from_bytes(data)` | Canonical serialization ([format](format.md)); loading starts a new lineage. |
| `==`, `hash()` | Version identity, not content equality. Compare contents with `diff_by_content(a, b).is_empty` (exact) or `content_digest()`; `to_bytes()` also encodes the commit message and timestamp. |

## Attributes

Nodes and edges carry versioned attributes: `bool`, 64-bit `int`, `float`, `str`, lists and
dicts with `str` keys, nested at most 32 levels ([semantics](semantics.md#attributes)). An
attribute is never `None` (remove it instead), so `None` always means *not set*; it is allowed
inside lists and dicts. An `array.array` is stored as a list of its elements, not as raw bytes.

```python
tagged = base.branch()
tagged.set_node_attr("Tokyo", "population", 14_000_000)
tagged.update_node_attrs("Osaka", {"population": 2_700_000, "port": True})
tagged.add_node("Sapporo", {"population": 1_960_000, "aliases": ("札幌",)})
tagged.set_edge_attr("Tokyo", "Nagoya", "line", "Tokaido")
tagged.set_edge_attributes({("Nagoya", "Osaka"): {"line": "Tokaido", "km": 186.6}})
census = tagged.commit("census")
assert census.node_attrs("Sapporo") == {"aliases": ["札幌"], "population": 1_960_000}
assert census.node_attr("Fukuoka", "population", 0) == 0           # default when not set
assert census.edges(data=True)[0] == ("Nagoya", "Osaka", 2, {"km": 186.6, "line": "Tokaido"})
assert cg.diff(base, census).node_attr_changes[0] == ("Osaka", "population", None, 2_700_000)

revised = census.branch()
revised.set_node_attr("Tokyo", "population", 14_100_000)
revised.del_node_attr("Osaka", "port")
history = revised.commit("revision").node_attr_history("Tokyo", "population")
assert [(old, new) for _, old, new in history] == [(None, 14_000_000), (14_000_000, 14_100_000)]
try:
    revised.del_node_attr("Fukuoka", "population")
    raise AssertionError("expected AttributeNotFoundError")
except cg.AttributeNotFoundError as exc:
    assert (exc.node, exc.key) == ("Fukuoka", "population")
```

Removing a node or edge removes its attributes. Weights stay separate from attributes: they are
the exact integers the indexes use, while attributes hold free-form data. Weights, including
`default_weight`, accept objects with `__index__` such as `numpy.int64` in `0..=2**64 - 1`.
Neither `bool` nor a float (even `3.0`) is a weight.

## Multigraphs: parallel edges

`Graph(multigraph=True)` keeps any number of keyed parallel edges per pair of nodes
([semantics](semantics.md#multigraphs)); everything else sees one edge per connected pair with
the smallest parallel weight:

```python
routes = cg.Graph(directed=False, multigraph=True)
routes.add_nodes(["Tokyo", "Osaka"])
assert routes.add_parallel_edge("Tokyo", "Osaka", 150, {"line": "Nozomi"}) == "0"   # automatic key
routes.add_parallel_edge("Osaka", "Tokyo", 480, key="night bus")
v1 = routes.commit("two routes")
assert v1.weight("Tokyo", "Osaka") == 150                                          # the projection
assert v1.parallel_edges() == [("Osaka", "Tokyo", "0", 150), ("Osaka", "Tokyo", "night bus", 480)]
assert v1.parallel_edge("Tokyo", "Osaka", "0") == (150, {"line": "Nozomi"})

timetable = v1.branch()                                            # many at once: (u, v, key, weight, attrs)
departures = [("Tokyo", "Osaka", None, 150, {"departs": 360 + 10 * i}) for i in range(100)]
assert timetable.add_parallel_edges(departures)[:3] == ["2", "3", "4"]             # keys, in input order

closure = v1.branch()
closure.remove_parallel_edge("Tokyo", "Osaka", "0")
night = v1.branch()
night.set_parallel_edge("Tokyo", "Osaka", "night bus", weight=450)
both = cg.merge(closure.commit("closure"), night.commit("faster bus"))   # key by key
assert both.parallel_edges() == [("Osaka", "Tokyo", "night bus", 450)] and both.weight("Osaka", "Tokyo") == 450
```

| Member | Description |
|---|---|
| `Graph(directed=True, multigraph=False)`, `multigraph` | Start a multigraph lineage; whether a graph or snapshot is one. |
| `add_parallel_edge(u, v, weight=1, attrs=None, *, key=None)` | Add a parallel edge; returns its key (automatic: the pair's parallel-edge count, increased until unused). |
| `add_parallel_edges(edges)` | Add `(u, v, key, weight)` or `(u, v, key, weight, attrs)` items atomically (a key of `None` is automatic); returns the keys in input order. Writes each pair of nodes once, where a call per edge copies the pair's parallel edges every time. |
| `set_parallel_edge(u, v, key, *, weight=None, attrs=None)`, `remove_parallel_edge(u, v, key)` | Replace the weight and/or attributes; remove one. |
| `parallel_edges(u=None, v=None, *, data=False)` | `(u, v, key, weight)` tuples (with `data=True` also the attributes), sorted; on a `Graph`, `u` and `v` are required. |
| `parallel_edge(u, v, key)`, `parallel_edge_count`, `parallel_edge_history(u, v, key)` | `(weight, attrs)`; the number of parallel edges; `(version_id, old, new)` changes with `(weight, attrs)` states. |

The single-edge editing methods raise `GraphKindError` on multigraphs (and the parallel-edge
methods on simple graphs). Diffs list parallel edges as records `{"attrs": ..., "weight": ...}`
in `edge_attr_changes`.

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
`weight_changes` (`(u, v, old, new)`), `node_attr_changes` (`(node, key, old, new)`),
`edge_attr_changes` (`(u, v, key, old, new)`; `None` = not set), `is_empty`, `len()`, `==`,
`inverse()`, `then(other, *, directed)`. `Diff(...)` builds a change set from explicit lists;
diffs pickle.

```python
undo = d.inverse()                                   # the change set that reverts d
assert undo == cg.diff(slow, fast)
assert d.then(undo, directed=True).is_empty          # d followed by its inverse: no change
copy = cg.Snapshot.from_bytes(fast.to_bytes())       # same content, new lineage
assert cg.diff_by_content(copy, fast).is_empty       # content diffs work across lineages
assert copy.content_digest() == fast.content_digest() != slow.content_digest()
assert slow.edge_history("Nagoya", "Osaka") == [(base.version_id, None, 2), (slow.version_id, 2, None)]
relabeled = base.branch().commit("same graph, other message", timestamp=2)
assert relabeled != base and relabeled.to_bytes() != base.to_bytes()     # another version, other bytes
assert cg.diff_by_content(relabeled, base).is_empty                       # the same content
```

`a.then(b, directed=...)` composes two change sets (`b` must start where `a` ends, otherwise
`InvalidValueError`). By default both inputs must include all projected edge changes for a
multigraph. If either contains only parallel-edge records for a pair, use
`a.then(b, directed=..., multigraph=True)`: it composes records and leaves projected edges
out of the result. `apply_diff` recomputes them from the records.

`diff_by_content(old, new)` compares snapshots of the same graph kind, even across lineages:
it sorts their node IDs and merges the sorted node and edge lists in `O(n log n + m)`.
If either has attributes, add `O(m log(d + 1))` for edge attribute lookups at maximum
degree `d`, plus the size of the attributes compared.

## Merging: `merge`, `merge_changes`, `merge_bases`, `apply_diff`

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

right.add_edge("Kyoto", "Fukuoka", 3)           # the branch goes on, and is merged again
further = right.commit("extension to Fukuoka")
changes = cg.merge_changes(merged, further)     # what the merge would change
assert changes.added_edges == [("Kyoto", "Fukuoka", 3)] and len(changes) == 1
assert cg.diff(merged, cg.merge(merged, further)) == changes
assert cg.merge_bases(merged, further) == [further.parent_id]     # merged before
assert cg.common_ancestor(merged, further) == base.version_id     # knows parents only
```

A merge starts from the version that both sides contain, merges included: `merge_bases` names it, or
several where branches have merged each other. `merge_changes` returns the change set of a merge
without making it, conflicts included ([semantics](semantics.md#changes-and-merges)).
`diff_since_common_ancestor(ours, theirs)` is the diff from the `common_ancestor` to `theirs`.

`merge`, `merge_changes`, `apply_diff`, `rebase`, `amend` and `revert`, and `publish` and `transaction` of
a [repository](#repositories-durable-shared-histories), take `implied_nodes=True` for graphs whose
nodes are only the ends of their edges. **Always pass it for RDF** ([why](rdf.md#merging-versions)). An
edge then brings its ends, a node goes with its last edge or attribute, and no conflict is about a node
([semantics](semantics.md#nodes-implied-by-their-edges)):

```python
line = cg.Graph(directed=True)
line.add_nodes(["depot", "stop", "yard"])
line.add_edges([("depot", "stop", 4), ("stop", "yard", 5)])
line = line.commit("two trips by way of the stop")
first, second = line.branch(), line.branch()
first.remove_node("depot")
second.remove_node("yard")
both = (first.commit("no depot"), second.commit("no yard"))
assert cg.merge(*both).nodes() == ["stop"]                  # nobody has removed it
assert cg.merge(*both, implied_nodes=True).nodes() == []    # and nothing uses it any more
```

The same functions take `resolve=` for what is in conflict: `"ours"` (what is there already wins),
`"theirs"` (the change wins), or a function that gets each `Conflict` and returns one of these,
`conflict.settle(value)`, or `None` to leave it. For a parallel edge, `conflict.settle` takes
`{"attrs": ..., "weight": ...}`. Weights above `2**63 - 1` can be integers up to `2**64 - 1`
or the decimal strings found in the records. A removal wins or loses as a whole
([semantics](semantics.md#settling-conflicts)):

```python
rival = conflicting.commit("the other change once more")
assert cg.merge(merged, rival, resolve="theirs").weight("Tokyo", "Nagoya") == 7
slower = cg.merge(merged, rival, resolve=lambda conflict: conflict.settle(max(conflict.ours, conflict.theirs)))
assert slower.weight("Tokyo", "Nagoya") == 7 and slower.has_edge("Osaka", "Kyoto")
```

`Conflict.kind` is `"edge"` (both sides changed the edge differently: `base`, `ours`, `theirs`
weights, `None` = absent), `"node_in_use"` (the change removes `node` but other `edges` still use
it), `"missing_endpoint"` (the change needs `node`, which would not exist, for `edge`),
`"attribute"` (both sides changed attribute `key` of `node` or `edge` differently: `base`, `ours`,
`theirs` values, `None` = not set), `"missing_attribute_target"` (the change sets attribute `key`
of a `node` or `edge` that would not exist) or `"attributes_in_use"` (the change removes a `node`
or `edge` that the other side gave the attributes `keys`).

## Time travel: timestamps, `ancestor` and `as_of`

Commits can carry caller-supplied timestamps (signed 64-bit `int`s on any scale; Chronograph never reads a clock),
and any earlier version of a history can be rebuilt from the stored deltas as that very version:

```python
timetable = cg.Graph(directed=True)
timetable.add_nodes(["Tokyo", "Osaka"])
timetable.add_edge("Tokyo", "Osaka", 180)
spring = timetable.commit("spring timetable", timestamp=20_260_401)
timetable.set_weight("Tokyo", "Osaka", 150)
summer = timetable.commit("faster trains", timestamp=20_260_701)
timetable.remove_edge("Tokyo", "Osaka")
closure = timetable.commit("closure", timestamp=20_260_901)

in_august = closure.as_of(20_260_815)                  # newest version at that time
assert in_august is not None and in_august.weight("Tokyo", "Osaka") == 150
assert closure.as_of(20_260_331) is None                # before the first commit
assert closure.ancestor(spring.version_id) == spring    # the same version, rebuilt
assert closure.parent() == summer
assert [t for _, t, _ in closure.timeline()] == [20_260_401, 20_260_701, 20_260_901]
assert cg.diff(in_august, closure).removed_edges == [("Tokyo", "Osaka", 150)]
```

Timestamps must not decrease along history (`TimeOrderError`); a commit without one takes its
parent's time for `as_of`. Several programs that publish to one ref with clocks of their own pass
`times="move"` ([repositories](#repositories-durable-shared-histories)). Rebuilding costs time proportional to the changes undone.

### Endless histories: `without_history`

Every snapshot keeps the changes of all commits before it, so a stream of commits that never ends
needs ever more memory. `without_history()` starts a new history from the same content, in `O(1)`;
the commits before it are freed when nothing refers to them any more. Indexes of the version move
across with `at` at no cost:

```python
meter = cg.Graph(directed=False)
meter.add_nodes(["plant", "relay", "home"])
meter.add_edges([("plant", "relay", 20), ("relay", "home", 20)])
now = meter.commit("start", timestamp=0)
route = cg.sssp(now, "plant", policy="dynamic")
kept = None
for tick in range(1, 10_001):
    meter.set_weight("plant", "relay", 20 + tick % 7)
    now = meter.commit(timestamp=tick)
    route = route.at(now)
    if tick % 1_000 == 0:
        kept, now = now, now.without_history()          # `kept` still opens the last 1,000 versions
        route = route.at(now)
        meter = now.branch()

assert (now.depth, now.timestamp, now.parent_id) == (0, 10_000, None)
assert route.distance_to("home") == 20 + 10_000 % 7 + 20
assert kept is not None and kept.depth == 1_000
earlier = kept.as_of(9_500)
assert earlier is not None and earlier.weight("plant", "relay") == 20 + 9_500 % 7
assert cg.diff(earlier, now).weight_changes == [("plant", "relay", 21, 24)]
```

`diff` works across the cut; `merge`, `rebase` and `common_ancestor` raise `LineageError`, because
the two histories have no version in common
([semantics](semantics.md#endless-histories-without_history)).

### Corrections: `rebase`, `amend`, `revert`

Corrections add commits instead of rewriting old ones, so the original history stays available:

```python
audited = cg.amend(closure, spring.version_id, cg.Diff(node_attr_changes=[("Osaka", "audited", None, True)]), "audit")
assert closure.ancestor(summer.version_id).node_attr("Osaka", "audited") is None   # original kept
assert [m for _, m in audited.history()] == ["spring timetable", "audit", "faster trains", "closure"]
assert audited.as_of(20_260_815).node_attr("Osaka", "audited") is True           # corrected past

reopened = cg.revert(closure, closure.version_id, "reopen")                       # undo the closure
assert reopened.weight("Tokyo", "Osaka") == 150

hotfix = summer.branch()                                                          # merged later
hotfix.add_node("Kobe")
kobe = hotfix.commit("add Kobe")
with_kobe = cg.merge(closure, kobe, "merge the hotfix")
assert not cg.revert(with_kobe, kobe.version_id).has_node("Kobe")                 # came in by merge
```

`rebase(snapshot, onto)` replays the commits that `onto` does not contain on top of it; one that
does not apply raises `ReplayConflictError` with its `version_id` and `conflicts`, and one that is earlier than its new parent
`TimeOrderError`, unless `times="move"` gives it the time of the parent.
`revert(snapshot, version_id, message="revert")` undoes a commit of `snapshot`'s history or one that
a merge brought into it (the merge commit records the version it merged, also in a
[repository](#repositories-durable-shared-histories)); any other commit raises `LineageError`
([corrections](semantics.md#corrections-rebase-amend-and-revert)). For RDF, pass `implied_nodes=True` to
all three. `resolve` settles conflicts, as for `merge`.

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
| `diff(other)` | `{node: (old, new)}` for changed distances (same root, direction and lineage; [what changed](#what-changed-between-two-versions)). |
| `with_policy(policy)` | Same index, other policy for future `at` calls (`O(1)`). |

`policy` is `"conservative"` (default: insertions and cost decreases are incremental, anything
else rebuilds) or `"dynamic"` (removals and cost increases are repaired too).
`shortest_path(snapshot, source, target)` answers a single pair without building an index.

Distances after `at()` always equal a fresh build. When several paths have the same cost, an
updated index may keep a different witness (`path_to`, `tree`) than a fresh build would choose:

```python
square = cg.from_edges([("s", "b"), ("b", "t"), ("s", "a")])
second = square.branch()
second.add_edge("a", "t")                            # a second route of the same cost
tip = second.commit("second route")
moved, fresh = cg.sssp(square, "s").at(tip), cg.sssp(tip, "s")
assert moved.distances() == fresh.distances()
for route in (moved.path_to("t"), fresh.path_to("t")):   # possibly different, both shortest
    assert sum(tip.weight(u, v) for u, v in zip(route, route[1:])) == fresh.distance_to("t")
```

## Connectivity and structure

```python
u = cg.from_edges([("a", "b"), ("b", "c"), ("d", "e")], directed=False)
comps = cg.connectivity(u, policy="dynamic")
assert comps.components() == [["a", "b", "c"], ["d", "e"]]
assert (comps.component_count, comps.component_size("a"), comps.connected("a", "c")) == (2, 3, True)
assert comps.representative("c") == "a"                        # the component's smallest ID names it
assert cg.connectivity(base, weak=True).component_count == 1    # directed graphs: weak only

assert cg.strongly_connected_components(base) == [["Fukuoka"], ["Nagoya"], ["Osaka"], ["Tokyo"]]
assert cg.topological_sort(base) == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
assert cg.minimum_spanning_forest(u) == [("a", "b", 1), ("b", "c", 1), ("d", "e", 1)]
assert cg.bfs(base, "Tokyo") == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
assert cg.dfs(base, "Tokyo") == ["Tokyo", "Nagoya", "Osaka", "Fukuoka"]
```

`Components` members: `connected(u, v)`, `component_size(u)`, `representative(u)`, `components()`,
`component_count`, `weak`, `policy`, `mode`, `stats`, `version_id`, `snapshot`, `at(target)`,
`diff(other)`, `with_policy(policy)`.

```python
ring = cg.from_edges([("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")], directed=False)
assert cg.bridges(ring) == [("c", "d")] and cg.articulation_points(ring) == ["c"]
calls = cg.from_edges([("main", "parse"), ("main", "load"), ("parse", "emit"), ("load", "emit")])
assert cg.dominator_tree(calls, "main") == {"emit": "main", "load": "main", "parse": "main"}

ranks = cg.pagerank(ring)                       # LDBC Graphalytics PageRank, deterministic
assert ranks.converged and abs(sum(ranks.scores.values()) - 1) < 1e-9
assert max(ranks.scores, key=ranks.scores.__getitem__) == "c"
communities = cg.label_propagation(ring)        # LDBC Graphalytics CDLP
assert communities.communities() == [["a", "b", "c", "d"]] and communities.converged
```

`bridges` / `articulation_points` (undirected graphs), `dominator_tree(snapshot, root)` (`{node:
immediate dominator}` for nodes reachable from `root`, root excluded),
`pagerank(snapshot, *, damping=0.85, max_iterations=100, tolerance=1e-10)` (a frozen
`PageRankResult` with `scores`, `iterations`, `converged`, `score(node)`) and
`label_propagation(snapshot, *, max_iterations=10)` (a `LabelPropagationResult` with `labels`,
`iterations`, `converged`, `label(node)`, `communities()`) depend only on the content: the same content in
another lineage or process gives identical results, bit for bit.

## Incremental analytics: strong components, triangles, cores, flows

Four more persistent indexes follow the `at()` contract of `Paths` and `Components` (same
`policy` argument, `mode`, `stats`, `with_policy`, `version_id`, `snapshot`, `diff`). Their results
always equal a fresh build on the target version.

```python
deps = cg.Graph(directed=True)
deps.add_nodes(["app", "lib", "util", "log"])
deps.add_edges([("app", "lib", 1), ("lib", "util", 1), ("util", "log", 1)])
v1 = deps.commit("acyclic")
scc = cg.strong_components(v1)
assert scc.is_acyclic() and scc.reaches("app", "log") and not scc.reaches("log", "app")
deps.add_edge("log", "lib")                     # closes a cycle
cyc = scc.at(deps.commit("cycle"))
assert (cyc.mode, cyc.is_acyclic(), cyc.components()) == ("incremental", False, [["app"], ["lib", "log", "util"]])

social = cg.from_edges([("ann", "bob"), ("bob", "cat"), ("cat", "ann"), ("cat", "dan")], directed=False)
tri, cores = cg.triangles(social), cg.core_numbers(social)
assert (tri.triangle_count, tri.triangles("cat"), tri.clustering("cat")) == (1, 1, 1 / 3)
assert cores.core_numbers() == {"ann": 2, "bob": 2, "cat": 2, "dan": 1} and cores.degeneracy == 2
clique = social.branch()
clique.add_edges([("dan", "ann", 1), ("dan", "bob", 1)])
k4 = clique.commit("clique")
assert (tri.at(k4).triangle_count, cores.at(k4).degeneracy, cores.at(k4).mode) == (4, 3, "incremental")

net = cg.from_edges([("s", "a", 3), ("s", "b", 2), ("a", "t", 2), ("b", "t", 3), ("a", "b", 1)])
flow = cg.max_flow(net, "s", "t")
assert (flow.value, flow.source_side(), flow.cut_edges()) == (5, ["s"], [("s", "a", 3), ("s", "b", 2)])
assert flow.flow() == [("a", "b", 1), ("a", "t", 2), ("b", "t", 3), ("s", "a", 3), ("s", "b", 2)]
spur = net.branch()
spur.add_node("c")
spur.add_edge("b", "c", 4)                      # away from the cut: proved locally
wider = flow.at(spur.commit("spur"))
assert (wider.mode, wider.value, wider.stats["reused_cut"]) == ("incremental", 5, True)
```

| Index | Graphs | Queries |
|---|---|---|
| `strong_components(snapshot, *, policy="conservative")` → `StrongComponents` | directed | `strongly_connected(u, v)`, `component_size(u)`, `representative(u)`, `reaches(u, v)`, `is_acyclic()`, `components()`, `component_count` |
| `triangles(snapshot, *, policy="conservative")` → `Triangles` | undirected | `triangle_count`, `triangles(node)`, `clustering(node)`, `average_clustering()`, `transitivity()`, `node_triangles()` |
| `core_numbers(snapshot, *, policy="conservative")` → `CoreNumbers` | undirected | `core_number(node)`, `degeneracy`, `k_core(k)`, `k_core_size(k)`, `core_numbers()` |
| `max_flow(snapshot, source, sink, *, policy="conservative")` → `MaxFlow` | both | `value`, `source_side()` (minimal minimum cut), `on_source_side(node)`, `cut_edges()`, `flow()` (one maximum flow, [not always that of a new index](semantics.md#analytics-indexes)), `source`, `sink` |

Insertions are incremental under both policies; with `policy="dynamic"` removals (and, for flows,
capacity decreases) are repaired too. Weights are ignored except by `max_flow`, where they are
capacities (an undirected edge carries flow either way). See
[semantics](semantics.md#analytics-indexes) for the exact rules and rebuild conditions. On some inputs,
such as loops or a graph without nodes, a function of the library and the index for the same measure
[differ](library.md#functions-and-indexes-of-the-same-measure).

### Minimum spanning forests

`spanning_forest(snapshot, *, policy="conservative")` → `SpanningForest` (undirected graphs) keeps
`minimum_spanning_forest` current: `edges()` always equals it on the index's version, ties included.
Members: `edges()`, `edge_count`, `total_weight`, `in_forest(u, v)`, plus `policy`, `mode`,
`stats`, `version_id`, `snapshot`, `at(target)`, `diff(other)` and `with_policy(policy)` as above.

```python
roads = cg.from_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 7)], directed=False)
forest = cg.spanning_forest(roads, policy="dynamic")
assert forest.edges() == [("a", "c", 2), ("b", "c", 1), ("c", "d", 7)] and forest.total_weight == 10
bypass = roads.branch()
bypass.add_edge("b", "d", 3)                     # lighter than c-d, the heaviest edge on b-c-d
closed = bypass.commit("bypass")
closed_road = closed.branch()
closed_road.remove_edge("b", "c")                # a-b (4) reconnects {b, d} with {a, c}
later = forest.at(closed).at(closed_road.commit("closure"))
assert later.edges() == cg.minimum_spanning_forest(later.snapshot) == [("a", "b", 4), ("a", "c", 2), ("b", "d", 3)]
assert (later.mode, later.stats["reconnected_edges"], later.in_forest("b", "c")) == ("incremental", 1, False)
```

An inserted or cheaper edge replaces the heaviest edge on the forest path between its endpoints
when it is lighter; with `policy="dynamic"` a removed or more expensive forest edge is replaced by
the lightest edge reconnecting its two trees. Both costs follow the forest paths and tree sides
an update visits, so they are not logarithmic: long paths make updates expensive, and an update
past its [work budget](semantics.md#work-budgets) rebuilds with a reason.

### Dominator trees

`dominators(snapshot, root, *, policy="conservative")` keeps the dominator tree of a control-flow
or dependency graph current across versions: a node `d` dominates `v` when every path from `root`
to `v` passes through `d`. It follows the same `at()` rules as the indexes above.

```python
prog = cg.Graph(directed=True)
prog.add_nodes(["entry", "loop", "body", "exit"])
prog.add_edges([("entry", "loop", 1), ("loop", "body", 1), ("body", "loop", 1), ("body", "exit", 1)])
p1 = prog.commit("loop")
doms = cg.dominators(p1, "entry")
assert doms.tree() == cg.dominator_tree(p1, "entry") == {"body": "loop", "exit": "body", "loop": "entry"}
assert doms.dominates("loop", "exit") and doms.idom("entry") is None
prog.add_edge("loop", "exit", 1)                  # an early exit
early = doms.at(prog.commit("break"))
assert (early.mode, early.idom("exit"), early.dominates("body", "exit")) == ("incremental", "loop", False)
assert early.stats["affected_nodes"] == 1
```

| Function | Returns | Members |
|---|---|---|
| `dominators(snapshot, root, *, policy="conservative")` | `Dominators` | `idom(node)` (`None` for the root and unreachable nodes), `dominates(a, b)`, `is_reachable(node)`, `tree()` (the dict of `dominator_tree`), `reachable_count`, `root`, `mode`, `policy`, `stats` (`searched_insertions`, `affected_nodes`, `moved_nodes`, `reached_nodes`, `recomputed_regions`, `recomputed_nodes`, `lost_nodes`, …), `version_id`, `snapshot`, `at(target)`, `diff(other)`, `with_policy(policy)` |

Unreachable nodes dominate nothing and are dominated by nothing. With `policy="dynamic"` a removal
recomputes the dominated subtree it touches; see
[semantics](semantics.md#analytics-indexes) for the costs and rebuild conditions.

### Incremental PageRank and local measures

`pagerank_index` keeps PageRank current by residual push with a guaranteed L1 error, and
`local_index` keeps any node-local function current by recomputing it only near the changes
([semantics](semantics.md#incremental-pagerank-and-local-measures)):

```python
web = cg.from_edges([("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")])
ranks = cg.pagerank_index(web, tolerance=1e-8)            # as pagerank(), within 1e-8 (L1)
assert ranks.mode == "build" and ranks.error_bound <= 1e-8
grown = web.branch()
grown.add_node("e")
grown.add_edges([("d", "e", 1), ("e", "a", 1)])
later = ranks.at(grown.commit("grown"))                  # pushes only what the change disturbed
assert later.mode == "incremental" and abs(sum(later.scores().values()) - 1) < 1e-7


def reach(s: cg.Snapshot, node: str) -> int:              # depends on one hop around the node
    return len(s.neighbors(node)) + len(s.predecessors(node))


degrees = cg.local_index(web, reach, radius=1)
moved = degrees.at(later.snapshot)
assert moved.value("e") == 2 and moved.stats["seeds"] == 3                # e, and d and a via its arcs
```

| Function | Returns | Members |
|---|---|---|
| `pagerank_index(snapshot, *, damping=0.85, tolerance=1e-6)` | `PageRankIndex` | `at(target)`, `score(node)`, `scores()`, `error_bound`, `damping`, `tolerance`, `mode`, `stats` (`reason`, `touched_nodes`, `pushes`, `cleanup`), `version_id`, `snapshot` |
| `local_index(snapshot, function, *, radius=1)` | `LocalIndex` | `at(target)`, `diff(other)`, `value(node)`, `values()`, `radius`, `function`, `mode`, `stats` (`seeds`, `recomputed`, `removed`), `version_id`, `snapshot` |

Both move to any version of the lineage (ancestors and siblings included).

The [WebAssembly engine](wasm.md#indexes-of-the-structure) has all of these indexes but `local_index`.

### What changed between two versions

`old.diff(new)` lists what an index answers differently for in another version, `{node: (old,
new)}` in ID order (for a spanning forest `{(u, v): (old, new)}`, the weights of the edges that
entered or left it). It reads the parts that the two indexes do not share, so after a small edit
it costs little on a large graph:

```python
assert scc.diff(cyc) == {"log": ("log", "lib"), "util": ("util", "lib")}   # the names of components
assert cores.diff(cores.at(k4)) == {"ann": (2, 3), "bob": (2, 3), "cat": (2, 3), "dan": (1, 3)}
assert forest.diff(forest.at(closed)) == {("b", "d"): (None, 3), ("c", "d"): (7, None)}
assert doms.diff(early) == {"exit": ("body", "loop")} and early.diff(doms) == {"exit": ("loop", "body")}
assert degrees.diff(moved) == {"a": (2, 3), "d": (1, 2)}      # e is new: cg.diff names it
```

Any two versions of a lineage compare, siblings included; every index has `diff` but
`PageRankIndex`, whose approximate scores all move a little. The indexes over rules, queries, shapes
and ontologies below have `changes(other)` instead, which lists what appeared and what disappeared
([semantics](semantics.md#differences-between-two-versions-of-an-index)). Their `timeline` method
returns a list of those changes, one per snapshot, starting at the index. Each snapshot must be the
same as or a descendant of the preceding one. An error names the version where the walk failed.

## Static algorithms: `chronograph.algorithms` and `chronograph.generators`

`chronograph.algorithms` holds more than 300 NetworkX-style functions that take a snapshot first
and node IDs as `str`; `chronograph.generators` builds classic, named and seeded random graphs.
The [algorithm library](library.md) page lists every function with its method and cost.
Mappings can be any `collections.abc.Mapping`. Two keys for the same node, ordered pair of
endpoints or layer raise `InvalidValueError`. In a matching, `{"a": "b", "b": "a"}` names
one edge. The node weights of `max_weight_clique` accept `__index__`.
When all measurements are plain `int`s, `numeric_assortativity_coefficient` subtracts them
before rounding, even for integers outside the float range. Otherwise it reads them as floats.

`linear_program` and `multicommodity_flow` return exact `Fraction`s with a checked certificate
([linear programs](linear-programming.md)); a `LinearProgram` can be changed and solved again from
the basis of an earlier result. Its variables and constraints can have
[names](linear-programming.md#names), and `rhs_range` and `cost_range` of a result say
[how far a price holds](linear-programming.md#how-far-a-price-holds). `multicommodity_flow` can `start`
from an [earlier result](linear-programming.md#a-flow-from-an-earlier-result). `verify` of a result checks it again, against a changed program or
another version of the graph, and `max_pivots` limits the work.
`integers` makes variables [whole numbers](linear-programming.md#integer-programs): the result then has the `tree`
that proves it, and `max_nodes` limits the search.

```python
from chronograph import algorithms as alg
from chronograph import generators as gen

kite = gen.krackhardt_kite_graph()
assert alg.shortest_path_length(kite, "0", "9") == 4
assert alg.shortest_path_length(kite, "0", "9", weighted=False) == 4
ranks = alg.personalized_pagerank(kite, {"0": 1.0})
assert max(ranks, key=ranks.get) == "0"
first, second = alg.kernighan_lin_bisection(kite, seed=1)
assert sorted(first + second) == sorted(kite.nodes())
ring = alg.relabel_nodes(gen.cycle_graph(4), lambda v: f"r{v}")      # graphs come back as snapshots
assert ring.nodes() == ["r0", "r1", "r2", "r3"] and ring.parent_id is None
try:
    alg.diameter(cg.from_edges([("a", "b"), ("c", "d")], directed=False))
    raise AssertionError("expected NotConnectedError")
except cg.NotConnectedError as exc:
    assert isinstance(exc, ValueError)
```

For `all_simple_paths`, `all_shortest_paths`, `find_cliques` and `all_topological_sorts`,
`limit` stops the search at a prefix of the sorted answers (`None` by default). To read
more, double the limit and skip the prefix already seen. Each call restarts the search.
For all-pairs shortest paths, pass blocks of source IDs instead: `sources` selects rows
of `all_pairs_shortest_path`, `all_pairs_shortest_path_length`, `all_pairs_dijkstra_path_length`,
`all_pairs_bellman_ford_path_length` and `johnson` without restricting destinations.

```python
seen, limit = 0, 2
while True:
    cliques = alg.find_cliques(kite, limit=limit)
    for clique in cliques[seen:]:
        assert clique
    if len(cliques) < limit:
        break
    seen, limit = limit, 2 * limit

nodes = kite.nodes()
total = 0
for start in range(0, len(nodes), 3):
    rows = alg.all_pairs_dijkstra_path_length(kite, sources=nodes[start:start + 3])
    total += sum(sum(row.values()) for row in rows.values())
assert total > 0
```

`louvain_communities` and `leiden_communities` take `max_moves` (`None` by default).
It counts local moves across levels, not visits or refinement. A further move raises
`ConvergenceError`, whose `best_communities` are the communities as they are then:

```python
try:
    communities = alg.louvain_communities(kite, seed=1, max_moves=1)
except cg.ConvergenceError as error:
    assert error.iterations == 1
    communities = error.best_communities
assert alg.is_partition(kite, communities)
```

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
roads = cg.from_edges([("x", "y", 2, {"surface": "gravel"})])   # (u, v, weight, attrs)
assert roads.edge_attrs("x", "y") == {"surface": "gravel"}
```

`from_edges` rejects a mapping for `edges` with `TypeError`: iterating it would discard the values.
It reads its input once and imports it as it reads, in chunks of at most 1,000,000
items, so a generator can stream a large edge list with only one chunk staged at a time. Each
`attrs` mapping is copied when its item is read, so a generator may reuse one mapping for every
item.

With NetworkX installed, `cg.from_networkx(graph, *, weight="weight", default_weight=1,
node_id=None, attributes=False, message="")` and `cg.to_networkx(snapshot, *, weight="weight")`
convert in both directions
(integer weights; `MultiGraph` and `MultiDiGraph` become multigraphs with string keys;
`node_id=str` converts non-string node labels).
`attributes=True` copies the other node and edge attributes (NumPy values become built-in values,
`None` values are skipped); `to_networkx` always includes attributes, and `weight=None` leaves the
weights out, for example when a float `weight` attribute travels as an attribute.

Often neither is needed. The functions of NetworkX take a snapshot in the place of a graph
(`nx.pagerank(base)`), and run natively on your own NetworkX graphs with `backend="chronograph"`
([NetworkX backend](networkx.md)). For them, a snapshot has the methods `is_directed()` and
`is_multigraph()`, which say the same as its properties `directed` and `multigraph`.

### Tables and data frames

`cg.from_arrow(edges, nodes=None, *, source="source", target="target", weight="weight", key="key",
id="id", directed=True, multigraph=False, default_weight=1, message="", timestamp=None)` builds the
root of a new lineage from a table of edges and, if you have one, a table of nodes. A table is
anything with the method `__arrow_c_stream__`: a data frame of Polars or pandas (2.2 or newer), a
PyArrow table or record batch reader, a DuckDB relation. `cg.to_arrow(snapshot, *, source="source",
target="target", weight="weight", key="key", id="id")` returns the edges and the nodes as two PyArrow
tables, the named tuple `ArrowTables(edges, nodes)`. Both need PyArrow (18 or newer):

```python
import polars as pl

roads = pl.DataFrame({
    "source": ["depot", "north", "depot"],
    "target": ["north", "east", "east"],
    "weight": [4, 3, None],
    "surface": ["paved", None, "gravel"],
})
places = pl.DataFrame({"id": ["depot", "harbour"], "size": [120, 45]})
network = cg.from_arrow(roads, places, directed=False, default_weight=9, message="import")
assert network.edges(data=True)[0] == ("depot", "east", 9, {"surface": "gravel"})
assert network.nodes(data=True)[0] == ("depot", {"size": 120})

edges, nodes = cg.to_arrow(network)
assert edges.column_names == ["source", "target", "weight", "surface"]
assert pl.DataFrame(edges).filter(pl.col("weight") > 3)["target"].to_list() == ["east", "north"]
assert cg.from_arrow(edges, nodes, directed=False).content_digest() == network.content_digest()
```

- **Columns.** The arguments name the columns that hold the ends of an edge, its weight and its key,
  and the ID of a node; every other column is an attribute. IDs and keys are strings, weights
  integers. The columns `weight` and `key` may be missing, and `weight=None` or `key=None` makes them
  attributes. The index of a pandas data frame is a column if it has a name, as after
  `df.groupby(["source", "target"]).sum()`. With `multigraph=True` every row is a parallel edge, with
  an automatic key where `key` has no value; otherwise a repeated edge is a `DuplicateEdgeError`.
- **Types.** Booleans, integers, floats, strings, lists, structs, maps with string keys and
  dictionary-encoded columns become attributes, and a null means that the attribute is not set
  ([the exact mapping](semantics.md#arrow-tables)). A column of another type, such as dates or
  decimals, is a `TypeError` that names it before any row is read: leave it out or cast it, for example
  with `roads.with_columns(pl.col("day").cast(pl.String))`. IDs that are numbers are cast the same way.
- **Python objects in pandas.** A column of `dtype=object` gets its type from what is in the cells, also from
  the scalars and arrays of NumPy, lists, tuples and dicts, whatever is in what. One without a common type,
  such as `True` next to `0.5`, is a `TypeError` that names it
  ([the rules](semantics.md#arrow-tables)).
- **Errors** in a cell name the row, counted from 0, and the column: `row 17 of the edges, column
  'weight': weight must be nonnegative, got -3`. The first bad row is reported, and no snapshot is made.
  What is wrong with an argument is noticed first, when a record batch reader still has all of its rows.
- **Memory.** No cell becomes a Python object: the columns are copied as they are, and the import runs
  with the interpreter detached. A stream is read in batches of at most 1,000,000 rows, so the rows of
  a `RecordBatchReader` or of a DuckDB query are never in memory all at once. The
  [measurements](performance.md#tables-and-rdflib-graphs-05) compare this with tuples.
- **`to_arrow`** has a row per edge or node, sorted by ID, and a column per attribute, sorted by name,
  whose type follows from the values: `bool`, `int64`, `double`, `string`, lists and structs. Weights are
  `uint64`. An attribute that is a number here and a string there has no such type and raises
  `InvalidValueError`, which names it; so does an attribute with the name of another column, until you
  pass a different name for that one, such as `weight="cost"`. For pandas, use
  `nodes.to_pandas(types_mapper=pd.ArrowDtype)`: its older types make floats of integers next to a null.

A table that is delivered again every day becomes the next version of the same history in three lines;
see [Version a data frame](recipes.md#version-a-data-frame).

### Arrays: `to_csr`

`cg.to_csr(snapshot, *, weight=None, reverse=False)` gives the edges of a version as arrays in compressed
sparse rows: to SciPy, to NumPy, and to graph libraries that take arrays or lists of numbers
([recipe](recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit)). No object is made for an edge:

```python
csr = cg.to_csr(base)
assert csr.nodes == ("Fukuoka", "Nagoya", "Osaka", "Tokyo")          # node i is the i-th ID
start, end = csr.indptr[csr.index("Tokyo")], csr.indptr[csr.index("Tokyo") + 1]
assert [csr.nodes[i] for i in csr.indices[start:end]] == ["Nagoya", "Osaka"]
assert csr.weights[start:end].tolist() == [3, 9]                     # exact, as uint64
assert [*zip(csr.rows, csr.indices)][0] == (1, 2)                    # the coordinates of an entry
```

| Member of `CsrArrays` | Description |
|---|---|
| `nodes`, `index(node)` | The IDs by number, sorted; the number of an ID (`NodeNotFoundError` without such a node). |
| `indptr`, `indices`, `weights`, `rows` | Read-only `memoryview`s of `int64`, `int32`, `uint64` (or `float64` for the values of an attribute) and `int32`; `numpy.asarray(csr.indices)` reads one in place. |
| `directed`, `reverse` | Whether the graph is directed (an undirected edge is in the rows of both ends), and whether the rows have the edges that arrive. |
| `to_scipy(dtype=None)` | A `scipy.sparse.csr_array` with memory of its own. |

## Queries: `query` and `execute`

`cg.query(snapshot, text, params=None, *, max_rows=None)` runs a read-only query in a subset of openCypher
(`MATCH`, `OPTIONAL MATCH`, `WHERE`, `WITH`, `UNWIND`, `RETURN`, `UNION`, `ORDER BY`, `SKIP`,
`LIMIT`, aggregation, `CASE`, list and pattern comprehensions, pattern predicates, variable-length patterns,
named and shortest paths;
see the [query language](query.md)) and returns a `QueryResult`.
`cg.execute(graph, text, params=None, *, max_rows=None)` runs a statement on a `Graph` workspace that may also
change it (`CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE`, `FOREACH`), atomically and
deterministically ([changing a workspace](query.md#changing-a-workspace)), and returns an
`ExecuteResult`:

```python
hubs = cg.query(base, "MATCH (a)-[e]->(b) WHERE weight(e) <= $max RETURN a, count(*) AS n ORDER BY n DESC, a", {"max": 4})
assert hubs.columns == ("a", "n") and list(hubs)[0] == {"a": "Nagoya", "n": 1}
assert cg.query(base, "MATCH (a)-->(b)-->(c) RETURN count(*)").value() == 3

work = base.branch()
done = cg.execute(work, "MATCH (o) WHERE id(o) = 'Osaka' CREATE (o)-[:ROAD {weight: 1}]->(k {name: 'Kyoto'}) RETURN id(k)")
assert done.value() == "4" and done.counters.edges_created == 1 and work.weight("Osaka", "4") == 1
```

A [path](query.md#paths) is a dict with its nodes and its relationships, and a pattern comprehension gives a list:

```python
way = cg.query(base, "MATCH p = shortestPath((a)-[*]->(b)) WHERE length(p) = 2 RETURN p ORDER BY p LIMIT 1").value()
assert len(way["nodes"]) == 3 and way["relationships"] == [list(hop) for hop in zip(way["nodes"], way["nodes"][1:])]
nexts = cg.query(base, "MATCH (a) WHERE id(a) = $a RETURN [(a)-->(b) | id(b)]", {"a": way["nodes"][0]}).value()
assert way["nodes"][1] in nexts
```

For both functions, `max_rows` bounds the rows of each step, including intermediate results
(`None` for no limit). Exceeding it raises `LimitExceededError`, not a shorter result.
For example, on this graph `MATCH (n) RETURN count(*)` needs more than one match even though
it returns one row. A query that stops early counts only the matches it needs:

```python
assert len(cg.query(base, "MATCH (n) RETURN n LIMIT 1", max_rows=1)) == 1
```

| Member | Description |
|---|---|
| `query(snapshot, text, params=None, *, max_rows=None)` | Run a query; `params` maps parameter names (`name` or `$name`) to values. |
| `explain(snapshot, text, params=None, *, run=False, max_rows=None)` | How `query` answers `text`, without running it: a `QueryPlan`, to `print`. With `run=True` it runs, and the steps have counts. A statement for `execute` has a plan too, but does not run ([slow queries](slow-queries.md)). |
| `QueryPlan.steps`, `.maintained`, `.reason`, `.rebuilds` | The `PlanStep`s in their order; whether a standing query of the text is maintained, and why not; if it is, the steps of subqueries whose changes need an evaluation from scratch (frozen dataclass). |
| `PlanStep.kind`, `.part`, `.binds`, `.access`, `.lookup`, `.estimate`, `.rows`, `.tried`, `.steps` | What a step is, the part of the query and the variables that it binds; how it finds its candidates and how many the choice was based on; with `run=True` the rows that it gave and the candidates that it looked at; the steps inside it (frozen dataclass). |
| `QueryResult.columns`, `.rows`, `iter(r)`, `len(r)`, `.column(name)`, `.value()` | Column names; tuples of values; `{column: value}` dicts; row count; one column (`NotFoundError` for another name); the single value (`InvalidValueError` unless there is one row and one column). |
| `execute(graph, text, params=None, *, max_rows=None)` | Run a statement on the workspace `graph`; its changes become pending changes of `graph`, and an error leaves `graph` unchanged. |
| `ExecuteResult` | A `QueryResult` (the rows of the statement's `RETURN`, if any) with `.counters`. |
| `UpdateCounters.nodes_created`, `.nodes_deleted`, `.edges_created`, `.edges_deleted`, `.properties_set`, `.labels_added`, `.labels_removed` | What the statement changed (frozen dataclass; omitted fields default to 0). |

## Standing queries: `standing_query` and `query_history`

`cg.standing_query(snapshot, text, params=None, *, policy="conservative", max_rows=None)` evaluates a query once
and returns a `StandingQuery` that follows versions: `at(target)` normally evaluates only the matches
that involve changed elements, and its `result` always equals `cg.query` on the version
([standing queries](standing-queries.md)):

```python
s1 = cg.Graph(directed=True)
s1.add_nodes(["x", "y", "z"])
s1.add_edges([("x", "y", 1), ("y", "z", 1)])
first = s1.commit("")
triangles = cg.standing_query(first, "MATCH (a)-->(b)-->(c)-->(a) RETURN count(*) AS n", policy="dynamic")
s1.add_edge("z", "x", 1)
closed = triangles.at(s1.commit(""))
assert (closed.mode, closed.result.value()) == ("incremental", 3)
feed = triangles.changes(closed)
assert (feed.added.rows, feed.removed.rows) == (((3,),), ((0,),))

# And back in time: what the query has returned, with the versions from which and until which.
history = cg.query_history(closed.snapshot, triangles.text)
assert [(span.row, span.until) for span in history.spans] == [((0,), closed.version_id), ((3,), None)]
```

A [row limit](standing-queries.md#row-limits) applies to each version separately. `standing_query` and
`query_history` maintain the result while no step has more than `max_rows` complete rows, and evaluate
the other versions from scratch. A failed `at` leaves
the previous version usable. `with_policy` keeps the limit; `changes` can compare different limits.

| Member | Description |
|---|---|
| `standing_query(snapshot, text, params=None, *, policy="conservative", max_rows=None)` | Evaluate a query as a standing query (errors like `query`). |
| `StandingQuery.result`, `.columns`, `len(sq)`, `.text`, `.params` | The result (a `QueryResult`, equal to `query` on the version, made anew on every access if it holds lists or dicts); its columns; its row count; the query. |
| `StandingQuery.at(target)`, `.with_policy(policy)`, `.mode`, `.policy`, `.stats`, `.version_id`, `.snapshot` | As for the other indexes; `stats` adds `changed_nodes`, `changed_edges`, `seeds`, `delta_rows`, `added_rows`, `removed_rows`, `affected_groups` and `work`. |
| `StandingQuery.maintained` | Whether `at` maintains the result incrementally (`False` for queries that standing queries evaluate from scratch, while a step has more than `max_rows` rows, and while there are too many matches to go through). |
| `StandingQuery.changes(other)`, `.timeline(versions)` | The rows added and removed from this version's result to `other`'s (`IndexMismatchError` for another query), and along a sequence of versions: `QueryChanges` (frozen dataclass) with `version_id`, `added` and `removed` (`QueryResult`s). |
| `query_history(snapshot, text, params=None, *, since=None, max_rows=None)` | The rows that a query has had along the history of `snapshot`, from the version `since` (its beginning if omitted): a `QueryHistory` with `columns`, `spans` and `stats`. Each `RowSpan` has the `row`, the versions `since` and `until` (`None`: it is still there), and their times `since_time` and `until_time` ([details](standing-queries.md#what-a-query-has-returned-query_history)). |

For RDF use [`sparql.standing_query`](sparql.md#standing-queries) with SPARQL instead of Cypher.

## Rules: `datalog`

`cg.datalog(snapshot, program, *, policy="conservative", max_facts=10_000_000, max_work=1_000_000_000)`
materializes a [Datalog](datalog.md) program — rules with recursion, stratified negation and
aggregates over `node`, `edge`, `attr`, `label` and the other snapshot relations — as an index
that follows versions like the others:

```python
rules = cg.datalog(base, "reach(X, Y) :- edge(X, Y).\nreach(X, Z) :- reach(X, Y), edge(Y, Z).")
assert rules.contains("reach", ("Tokyo", "Fukuoka")) and rules.relations() == {"reach": 2}
steps = rules.explain("reach", ("Tokyo", "Fukuoka"))
assert steps is not None and steps[0]["kind"] == "rule" and steps[-1]["kind"] == "snapshot"
extended = base.branch()
extended.add_node("Kobe")
extended.add_edge("Fukuoka", "Kobe", 5)
found = rules.changes(rules.at(extended.commit("extended")))
assert ("Tokyo", "Kobe") in found.added["reach"] and found.removed == {"reach": []}
```

| Member | Description |
|---|---|
| `datalog(snapshot, program, *, policy="conservative", max_facts=10_000_000, max_work=1_000_000_000)` | Evaluate a program (`QuerySyntaxError` with `.position` for a malformed, unsafe or unstratifiable one; `LimitExceededError` above a limit). |
| `Datalog.relation(name, pattern=None)`, `.count(name, pattern=None)`, `.contains(name, fact)`, `.relations()`, `.fact_count` | Sorted facts as tuples, with a pattern such as `("a", None)` only those that agree with it; their number; one fact; `{name: arity}` of the derived relations; all derived facts. |
| `datalog_explain(snapshot, program, *, run=False, max_facts=10_000_000, max_work=1_000_000_000)` | How `datalog` evaluates a program: a `DatalogPlan`, to `print`. No rule is evaluated without `run=True`, which counts what every step reads and gives ([slow queries](slow-queries.md#the-rules-of-a-datalog-program)). |
| `DatalogPlan.rules`, `.facts`, `.work`, `.rounds` | The `RulePlan`s in the order in which they are evaluated; with `run=True` the numbers of the whole evaluation (frozen dataclass). |
| `RulePlan.relation`, `.clause`, `.text`, `.recursive`, `.steps`, `.matches`, `.facts`, `.work`, `.rounds` | A rule and the `PlanStep`s of its body; with `run=True` how often the body held, the facts of the relation, what the rule read, and the rounds of a relation in a recursion (frozen dataclass). |
| `Datalog.explain(name, fact)` | A derivation as a list of step dicts (`relation`, `fact`, `kind`, `clause`, `text`, `bindings`, `premises`), or `None`. |
| `Datalog.changes(other)` | The facts that appear and disappear from this version to `other`'s (`IndexMismatchError` for another program): `DatalogChanges` with `version_id`, and `added` and `removed` as `{name: facts}`, an entry for every derived relation. |
| `Datalog.timeline(versions)` | One `DatalogChanges` per snapshot. |
| `datalog_history(snapshot, program, relation, pattern=None, *, since=None, policy="dynamic", max_facts=10_000_000, max_work=1_000_000_000)` | A `QueryHistory` of the facts of a derived relation (with a pattern as for `relation`, only of those that agree with it) from version ID `since` (the root by default). The columns are `"0"`, `"1"`, …; the limits apply to each version. |
| `Datalog.at(target)`, `.with_policy(policy)`, `.mode`, `.policy`, `.stats`, `.version_id`, `.snapshot`, `.program` | As for the other indexes; `stats` adds `changed_facts`, `inserted_facts`, `deleted_facts`, `overdeleted_facts`, `rederived_facts`, `derivations`, `iterations` and `work`. |

## RDF: `chronograph.rdf`

`chronograph.rdf` reads and writes N-Triples, N-Quads, Turtle, TriG and RDF/XML (RDF 1.2) and
[JSON-LD 1.1](rdf.md#json-ld-11) (`jsonld`, `json-ld`, `application/ld+json`, `.jsonld`), and
canonicalizes with RDFC-1.0. A document becomes a directed multigraph in which every triple is a
parallel edge keyed by its predicate and literal-valued annotations are edge attributes; see
[RDF](rdf.md) for the mapping, the formats and the limits.

```python
from chronograph import rdf

flu = rdf.parse('<http://ex/flu> <http://ex/causedBy> <http://ex/virus> {| <http://ex/source> "ICD-11" |} .', "turtle")
assert flu.multigraph and len(flu) == 2
assert rdf.triples(flu) == [rdf.Triple("http://ex/flu", "http://ex/causedBy", "http://ex/virus")]
assert flu.parallel_edge("http://ex/flu", "http://ex/virus", "http://ex/causedBy")[1] == {
    "http://ex/source": "ICD-11"
}
assert rdf.parse(rdf.serialize(flu, "nquads"), "nquads").content_digest() == flu.content_digest()
```

| Member | Description |
|---|---|
| `rdf.parse(source, format=None, *, base=None, message="", work_limit=None, contexts=None, expand_context=None, rdf_direction=None, dropped="ignore")` | The snapshot of a document (`str` text, UTF-8 bytes, or an `os.PathLike` path whose extension gives the format): the root of a new lineage. JSON-LD contexts come only from `contexts` (URL → dict or text with `@context`); `expand_context` gives an initial context. |
| `rdf.parse_dataset(source, format=None, *, base=None, contexts=None, expand_context=None, rdf_direction=None, dropped="ignore")` | Quads as `Quad(subject, predicate, object, graph)` node IDs without a snapshot, in document order (JSON-LD: distinct, sorted). Blank nodes keep the document's labels; the others are `_:g0`, `_:g1`, ..., without the numbers the document uses. |
| `rdf.load_into(graph, source, format=None, *, base=None, work_limit=None, contexts=None, expand_context=None, rdf_direction=None, dropped="ignore")` | Replace a directed multigraph workspace's content with a document, changing only what differs (one commit = the triple-level change). |
| `rdf.append_into(graph, source, format=None, *, base=None, work_limit=None, contexts=None, expand_context=None, rdf_direction=None, dropped="ignore")` | Add a document to a directed multigraph workspace: the RDF merge, in which the document's blank nodes are new ones whatever their labels. All or nothing. |
| `rdf.serialize(snapshot, format="turtle", *, prefixes=None, graph=..., context=None, contexts=None, compact_arrays=True, use_native_types=False, use_rdf_type=False, rdf_direction=None)` | Canonical N-Triples / N-Quads, readable Turtle / TriG / RDF/XML with `prefixes` added to `rdf.PREFIXES`, or [JSON-LD](rdf.md#json-ld-11) with optional native numbers and booleans, ordinary `rdf:type` and a direction mapping. JSON-LD is expanded by default. Supply `context` as a dictionary, list, JSON text or URL in `contexts` to compact it; `compact_arrays=False` keeps single values in arrays. Omit `graph` for the dataset or write one graph: `None` (default), a name, several names or `"union"` (all), each triple once. |
| `rdf.jsonld_expand(document, *, base=None, contexts=None, expand_context=None)` | Expand JSON-LD text, bytes or a path to a JSON array as text. No RDF conversion or network requests. |
| `rdf.jsonld_compact(document, context, *, base=None, contexts=None, expand_context=None, compact_arrays=True, compact_to_relative=True)` | Expand then compact to JSON text with the supplied context, preserving indexes and blank labels. Set `compact_to_relative=False` to keep absolute identifiers. |
| `rdf.from_rdflib(graph, *, message="", work_limit=None)`, `rdf.to_rdflib(snapshot, *, dataset=False)` | The snapshot of an `rdflib.Graph` or `rdflib.Dataset`, as `parse` makes it of the same RDF; an `rdflib.Graph`, or with `dataset=True` an `rdflib.Dataset` with the named graphs, of what a snapshot holds ([details](rdf.md#rdflib-graphs)). |
| `rdf.canonicalize(source, format=None, *, base=None, graph=..., hash="sha256", work_limit=None, contexts=None, expand_context=None, rdf_direction=None, dropped="ignore")` | RDFC-1.0 canonical N-Quads of a snapshot or a document. `graph` selects as for `serialize`; `dropped` is for documents only. |
| `rdf.triples(snapshot, graph=None)`, `rdf.quads(snapshot)`, `rdf.graphs(snapshot)`, `rdf.edge_key(predicate, graph=None)` | Triples of the default or a named graph; all quads; named graph names (`InvalidValueError` if a parallel edge that they read is [no triple](rdf.md#the-mapping)); the key of a triple's parallel edge. |
| `rdf.term(node_id)`, `rdf.iri(value)`, `rdf.blank(label)`, `rdf.literal(value, datatype=None, *, language=None, direction=None)`, `rdf.triple_term(subject, predicate, object)` | Decode a node ID into a `Term` (`kind`, `value`, `datatype`, `language`, `direction`, `subject`, `predicate`, `object`); build node IDs (`literal` also takes `bool`, `int`, `float`, `Decimal`, `date` and `datetime`). |
| `rdf.value(node_id)`, `rdf.is_well_formed(node_id)`, `rdf.compare(a, b)` | The Python value of a literal; whether its lexical form is valid for its datatype; XPath/SPARQL value order (`-1`, `0`, `1` or `None`). |
| `rdf.expand(curie, prefixes=None)`, `rdf.compact(iri, prefixes=None)` | CURIEs with `rdf.PREFIXES` (`rdf`, `rdfs`, `xsd`, `owl`, `attr`) and `prefixes`. |

JSON-LD and RDF/XML can [omit statements](rdf.md#dropped-statements) without a syntax error. The five document
readers above accept `dropped="ignore"` (the default), `"error"` to raise `RdfSyntaxError` at the
first omission, or a callable. It receives one dictionary for each of the first 100 omissions in
processing order. `reason` and `value` are strings; `line` and `column` count from one, `offset`
counts bytes from zero, and `count` gives the total, even above 100. If the callable raises,
`load_into` and `append_into` do not apply the import. `python -m chronograph` warns on standard
error with the total and the first omission, and continues. A [merge](git.md#json-ld) warns
once if it falls back to one side's text or writes the graph anew.

```python
omissions = []
assert rdf.parse_dataset('{"name":"Ann"}', "jsonld", dropped=omissions.append) == []
assert omissions[0]["reason"] == "unmapped_property"
assert omissions[0]["value"] == "name"
```

## Validation: `chronograph.shacl`

`chronograph.shacl` validates the RDF of a snapshot against a [SHACL](shacl.md) shapes graph, whose
constraints may be SPARQL queries, and keeps the results current as an index that follows versions like
the others:

```python
from chronograph import shacl

people = rdf.parse('<http://ex/ann> a <http://ex/Person> .', "turtle")
person_shape = shacl.Shapes("""
    @prefix sh: <http://www.w3.org/ns/shacl#> .
    <http://ex/PersonShape> sh:targetClass <http://ex/Person> ;
        sh:property [ sh:path <http://ex/name> ; sh:minCount 1 ] .
""")
check = shacl.validator(people, person_shape, policy="dynamic")
assert not check.conforms and check.results[0].focus_node == "http://ex/ann"
assert any(t.object == shacl.SH + "ValidationReport" for t in rdf.triples(check.report()))
```

| Member | Description |
|---|---|
| `shacl.Shapes(source, format=None, *, base=None, graph=None, contexts=None, expand_context=None, rdf_direction=None, imports=None)` | A compiled shapes graph from a document (text, UTF-8 bytes or a path; Turtle by default) or a snapshot holding RDF, with the [JSON-LD options](rdf.md#json-ld-11) of `rdf.parse` (`InvalidValueError` for an ill-formed shapes graph, also one with a query that cannot be used or a [recursion through a negation](shacl.md#recursive-shapes)); `imports` has the graphs that [`owl:imports`](shacl.md#shapes-graphs-that-import-others) names, by IRI; `.shape_count`, `.targeted_shapes`, `.missing_imports`. |
| `shacl.validator(data, shapes, *, policy="conservative", graph=None, max_solutions=None)` | Validate the default graph of `data`, or the graphs that `graph` selects, against `Shapes` or a shapes snapshot; `data` can also be an `ontology.Reasoner`, whose [entailments](shacl.md#validating-what-an-ontology-entails) are validated. `InvalidValueError` for shapes that require entailments (`sh:entailment`) which `data` does not have. |
| `Validator.conforms`, `.results`, `.result_count`, `.results_for(node)`, `.focus_node_count` | Whether there is no result; the sorted `ValidationResult(focus_node, path, value, source_shape, constraint_component, severity, messages, source_constraint)` tuples; their number; those of one focus node; the (shape, focus node) pairs validated. |
| `Validator.focus_node_counts`, `.severity_counts` | [How much was validated](shacl.md#how-much-was-validated): the number of focus nodes of each targeted shape, zero included, and a `Counter` of the results by severity. |
| `Validator.check(node, shape)` | The results of [one node](shacl.md#one-node) for one shape, which needs no target: a tuple, empty if the node conforms (`InvalidValueError` if there is no such shape). |
| `Validator.explain(result)` | [Why a value does not conform to a nested shape](shacl.md#why-a-value-does-not-conform-to-a-nested-shape): a tuple of the results of the shapes inside. |
| `Validator.report(*, details=False)` | The report graph (`sh:ValidationReport`) as the root snapshot of a new lineage, with the explanations as `sh:detail` if `details`. |
| `Validator.changes(other)` | The results that appear and disappear from this version to `other`'s (`IndexMismatchError` for other shapes or another data graph): `ValidationChanges` (frozen dataclass) with `version_id`, `added` and `removed`. |
| `Validator.timeline(versions)` | One `ValidationChanges` per snapshot. |
| `shacl.history(snapshot, shapes, *, since=None, policy="dynamic", graph=None, max_solutions=None)` | A `QueryHistory` of validation results on the selected graphs from version ID `since` (the root by default). `snapshot` can also be an `ontology.Reasoner`: then each version of its snapshot is validated with what follows there. Its one column, `result`, holds a `ValidationResult`. |
| `Validator.at(target)`, `.with_policy(policy)`, `.mode`, `.policy`, `.stats`, `.version_id`, `.snapshot`, `.shapes`, `.graph`, `.reasoner` | As for the other indexes (a validator of entailments moves its `reasoner` along, or takes the moved one as `target`); `stats` adds `changed_triples`, `affected_focus_nodes`, `validated_focus_nodes`, `inserted_results`, `removed_results`, `search_steps` and `work`. |
| `shacl.SH`, `shacl.VIOLATION`, `shacl.WARNING`, `shacl.INFO` | The SHACL namespace and the three severities. |

As for `sparql.query`, `max_solutions` bounds the solutions any step of each SPARQL query may
produce, not the number of validation results. By default there is no limit. `at`, `with_policy`
and copies keep the limit. A query beyond it ends validation with `LimitExceededError` naming the
shape; the previous validator stays usable.

## Ontologies: `chronograph.ontology`

`chronograph.ontology` reasons over RDF snapshots with RDFS and OWL 2 RL, aligns ontologies,
repairs the correspondences that make classes unsatisfiable and integrates ontologies with
provenance; see [Ontologies](ontology.md) for the tutorial, the rule coverage and the guarantees.

```python
from chronograph import ontology

zoo = rdf.parse("<http://ex/Cat> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex/Animal> .", "turtle")
reasoner = ontology.reasoner(zoo, "owl-rl")
assert reasoner.is_subclass("http://ex/Cat", "http://ex/Animal") and reasoner.unsatisfiable_classes() == []
```

| Member | Description |
|---|---|
| `ontology.reasoner(snapshot, profile="owl-rl", *, graph=None, policy="conservative", max_facts=10_000_000, max_work=1_000_000_000, rules=None)` | A `Reasoner` over the default graph, or over the graphs that `graph` selects, with the [rules of your own](ontology.md#rules-of-your-own) in `rules` (`own_rules`) beside those of the profile: `triples()`, `inferred()`, `contains`, `classes()`, `is_subclass`, `superclasses(cls)`, `subclasses(cls)`, `subsumptions()`, `equivalent_classes()`, `unsatisfiable_classes()`, `inconsistencies()`, `explain`, `materialize`, and `at` / `with_policy` / `mode` / `stats` as for the other indexes. |
| `Reasoner.changes(other)` | The entailments that appear and disappear from this version to `other`'s (`IndexMismatchError` for another profile or other graphs): `EntailmentChanges` (frozen dataclass) with `version_id`, and `added` and `removed` as `Entailments(triples, unsatisfiable_classes, inconsistencies)`. |
| `Reasoner.timeline(versions)` | One `EntailmentChanges` per snapshot. |
| `ontology.history(snapshot, profile="owl-rl", *, subject=None, predicate=None, object=None, since=None, graph=None, policy="dynamic", max_facts=10_000_000, max_work=1_000_000_000, rules=None)` | A `QueryHistory` of entailed triples (assertions included) from version ID `since` (the root by default). Match node IDs or leave `None` for any term. Every row holds all three IDs: `subject`, `predicate`, `object`. |
| `ontology.align(a, b, *, left_graph=None, right_graph=None, threshold=0.6, structural=True, properties=True, subsumptions=False)`, `ontology.evaluate(found, reference)` | Scored `Correspondence(source, target, relation, confidence, kind, matcher)`s between two ontologies, the default graphs or those that `left_graph` and `right_graph` select; precision, recall and F1 against a reference. |
| `ontology.repair(a, b, alignment, *, left_graph=None, right_graph=None, method="auto", profile="owl-rl", exact_limit=40, max_nodes=1_000_000, max_updates=10_000, max_facts=10_000_000, max_work=1_000_000_000)` | The correspondences to remove so that no class becomes unsatisfiable (`Repair`: `kept`, `removed` with their conflicts, `optimal`, `loss`). |
| `ontology.integrate(a, b, alignment, *, left_graph=None, right_graph=..., graph=..., repair=True, vocabulary="owl", provenance="chronograph.ontology", message="integrate")` | Takes the options of `ontology.repair` too. An `Integration`: the integrated snapshot (correspondences annotated with `confidence`, `matcher`, `provenance`), a taxonomy view and a report. `graph` is the graph that gets the result (that of `left_graph` if not given); without `right_graph` the named graphs of `b` come along. |
| `ontology.generate_pair(seed=0, *, classes=60, label_noise=0.3, ...)`, `ontology.rules(profile="owl-rl")` | A seeded ontology pair with its reference alignment; the rules of a profile with their coverage. |

## SPARQL: `chronograph.sparql`

`chronograph.sparql` runs SPARQL 1.1 queries on snapshots that hold RDF and SPARQL 1.1 Update
requests on workspaces, both with the triple terms and annotations of SPARQL 1.2, reading the RDF
mapping directly; see [SPARQL](sparql.md) for the supported language, the order of solutions and the
update semantics.

```python
from chronograph import sparql

rows = sparql.select(flu, "SELECT ?cause { <http://ex/flu> <http://ex/causedBy> ?cause }")
assert list(rows) == [{"cause": "http://ex/virus"}]
work = flu.branch()
assert sparql.update(work, "INSERT DATA { <http://ex/virus> a <http://ex/Pathogen> }").inserted == 1
typed = work.commit("typed")
watch = sparql.standing_query(flu, "ASK { ?x a <http://ex/Pathogen> }")
assert watch.at(typed).result == sparql.ask(typed, watch.text) is True
```

| Member | Description |
|---|---|
| `sparql.query(snapshot, text, params=None, *, base=None, now=None, seed=0, max_solutions=None, service=None)` | Run a query: `Solutions` (`SELECT`), `bool` (`ASK`) or `Triples` (`CONSTRUCT`, `DESCRIBE`). `params` binds variables to node IDs or Python values; `now` is `NOW()`, `seed` drives `RAND()` and UUIDs, `max_solutions` bounds intermediate results (`LimitExceededError`). `service` is a function that answers [`SERVICE`](sparql.md#other-endpoints-service): it gets the IRI and the text of a query and returns `Solutions`. |
| `sparql.select`, `sparql.ask`, `sparql.construct` | Same arguments as `query`, but each returns only one type: `Solutions`, `bool` or `Triples`, respectively. Another query form raises `InvalidValueError`. Use `query` for `DESCRIBE`. |
| `sparql.explain(snapshot, text, params=None, *, run=False, base=None, now=None, seed=0, max_solutions=None, service=None)` | How `query` answers `text`: a `cg.QueryPlan`, as from `cg.explain` ([slow queries](slow-queries.md)). `service` is called only with `run=True`. |
| `sparql.standing_query(snapshot, text, params=None, *, base=None, now=None, seed=0, max_solutions=None, policy="conservative")` | A [standing SELECT or ASK](sparql.md#standing-queries) with the same options. The dynamic policy also maintains removals. |
| `sparql.StandingQuery.result`, `.variables`, `len(index)`, `.text`, `.params` | `Solutions` or `bool` as for `query`, variable names, row count (one or zero for `ASK`), query text and bindings as RDF node IDs. |
| `.at(target)`, `.with_policy(policy)`, `.maintained`, `.mode`, `.stats`, `.policy`, `.version_id`, `.snapshot` | Move to a descendant, change policy, or inspect the current version. `stats` reports the work and the reason for any rebuild. |
| `.changes(other)`, `.timeline(versions)` | A `sparql.QueryChanges` with `version_id`, `added` and `removed` (`Solutions`, multiset difference of the pages; one empty row represents true), or one per step. |
| `sparql.query_history(snapshot, text, params=None, *, since=None, base=None, now=None, seed=0, max_solutions=None)` | The solutions that a query has had along the history of `snapshot`, with the versions and times in which they came and went: a `cg.QueryHistory` whose rows hold node IDs ([details](sparql.md#what-a-query-has-returned-query_history)). |
| `sparql.update(graph, text, params=None, *, base=None, now=None, seed=0, max_solutions=None, load=None, service=None)` | Apply an [update request](sparql.md#updates) to a workspace, all or nothing: an `UpdateResult(operations, deleted, inserted)`. `params` takes the same values as for `query` and binds variables in every operation, including `INSERT DATA` and `DELETE DATA`. `load` is a function that gets the IRI of a [`LOAD`](sparql.md#loading-documents-load) and returns the document, `(data, format)` or a snapshot. `service` as for `query`. |
| `Solutions.variables`, `.rows`, `.column(variable)`, `.value()`, iteration | Projected variables; rows of node IDs (`None` when unbound); one column (`NotFoundError` for another name); the only value (`InvalidValueError` unless there is one row and one variable); one dict per row. |
| `Solutions.to_json()`, `.to_xml()`, `.to_csv()`, `.to_tsv()` | The document in one of the [results formats](sparql.md#results-formats). `InvalidValueError` from `to_xml` for control characters, which XML 1.0 cannot write. |
| `Triples.triples`, `.to_snapshot(message="")`, `.serialize(format="turtle", *, prefixes=None)` | `rdf.Triple`s of node IDs; the root snapshot of a new lineage holding them; an RDF document. |
| `sparql.read_results(data, format)` | The `Solutions` or `bool` of a document in the JSON, XML or TSV [results format](sparql.md#reading-results), text or bytes, for example the answer of an endpoint. `RdfSyntaxError` for malformed data, `InvalidValueError` for CSV, which has no types. |
| `sparql.to_json(result)`, `sparql.to_xml(result)` | A `SELECT` or `ASK` result in the SPARQL 1.1 Query Results JSON Format or the SPARQL Query Results XML Format. |

## Repositories: durable, shared histories

A `Repository` stores whole histories on disk under their commit IDs, with named refs that any
number of threads and processes can update safely ([semantics](semantics.md#repositories),
[layout](format.md#repositories)):

```python
with tempfile.TemporaryDirectory() as tmp:
    repo = cg.Repository.init(Path(tmp) / "network")          # Repository(path) opens one
    repo.publish("main", base, base=None)                      # store and create ref "main"
    assert repo.get_ref("main") == base.commit_id and base.commit_id in repo

    with repo.transaction("main", message="Kyoto") as work:   # branch, edit, commit, publish
        work.add_node("Kyoto")
        work.add_edge("Osaka", "Kyoto", 1)

    def add_toll(tip: cg.Snapshot | None) -> cg.Snapshot:     # serializable read-modify-write
        assert tip is not None
        work = tip.branch()
        tolls = tip.edge_attr("Tokyo", "Osaka", "tolls", 0)
        assert isinstance(tolls, int)
        work.set_edge_attr("Tokyo", "Osaka", "tolls", tolls + 1)
        return work.commit("toll")

    repo.update("main", add_toll)
    reader = cg.Repository(repo.path)                          # another handle or process
    tip = reader.checkout("main")
    assert tip.has_node("Kyoto") and tip.edge_attr("Tokyo", "Osaka", "tolls") == 1
    assert [c.message for c in reader.log(tip.commit_id)] == ["baseline", "Kyoto", "toll"]
    assert [c.message for c in reader.log(tip.commit_id, limit=2)] == ["toll", "Kyoto"]

    mirror = repo.clone_to(Path(tmp) / "mirror")               # replication: push/fetch/pull
    work = mirror.checkout("main").branch()
    work.remove_node("Kyoto")
    mirror.publish("main", work.commit("close Kyoto"), base=tip.commit_id)
    assert mirror.push(repo, "main") == repo.get_ref("main")

    with repo.serve(token="s3cret") as server:                 # the same over HTTP
        remote = cg.RemoteRepository(server.url, token="s3cret")
        laptop = cg.Repository.clone_from(remote, Path(tmp) / "laptop")
        with laptop.transaction("main", message="Nara") as work:
            work.add_node("Nara")
        laptop.push(remote, "main")
        assert repo.checkout("main").has_node("Nara")
        assert repo.get_ref("main") in remote                  # the server looks at its disk

    repo.publish("trial", tip.branch().commit("trial"), base=None)
    repo.update_ref("trial", None, expected=repo.get_ref("trial"))
    assert len(repo.gc(min_age_seconds=0, dry_run=True).removed) == 1   # no ref reaches it
    short = repo.compact_ref("main", keep_last=2)              # a root and the last two commits
    assert [c.message for c in repo.log(short.commit_id)] == ["toll", "close Kyoto", "Nara"]
    assert len(repo.gc(min_age_seconds=0).removed) == 6        # the trial and the old history
    assert repo.pack(min_age_seconds=0).packed == 3            # one file instead of three

    work = short.branch()
    work.add_node("Uji")
    uji = work.commit("Uji")
    with repo.transaction("main", message="Kobe") as work:
        work.add_node("Kobe")
    both = cg.merge(repo.checkout("main"), uji, "merge Uji")
    repo.publish("main", both, base=repo.get_ref("main"))
    again = cg.Repository(repo.path)                           # what was merged is stored with it
    assert again.log(both.commit_id)[-1].merged == uji.commit_id
    unwanted = again.load(uji.commit_id).version_id
    assert not cg.revert(again.checkout("main"), unwanted).has_node("Uji")
```

| Member | Description |
|---|---|
| `Repository(path, *, lock_timeout=10.0)`, `Repository.init(path, *, lock_timeout=10.0)` | Open an existing repository; create one (or open the one there). `path`, `lock_timeout` are properties. The timeout in seconds must satisfy `0 <= lock_timeout < 2**64`. |
| `store(snapshot)`, `load(commit_id)`, `commit_id in repo` | Store a history, with those of merged versions, back to the first commit that is stored (returns the commit ID); load a version, verifying every object that is read (what the handle remembers comes from memory); whether a commit is on disk now, whatever the handle remembers ([how long the answer holds](semantics.md#garbage-collection)), or a `RepositoryError` if a pack that may hold it cannot be read. |
| `log(commit_id, *, limit=None, after=None)` | `CommitInfo` records (`commit_id`, `parent`, `merged`, `message`, `timestamp`) including merged commits. With neither option, the whole history, oldest first. With a nonnegative limit, read and check up to that many commits, newest first (nearest by number of links, parent before the version merged). `after` resumes this newest-first order after the given commit ID, even without a limit. An ID outside the history raises `InvalidValueError`. |
| `is_ancestor(ancestor, descendant)` | Whether the history of one stored commit holds another ([histories](semantics.md#repositories)). |
| `refs()`, `get_ref(name)`, `checkout(name)` | `{name: commit_id}`; one ref (`None` if absent); its version. |
| `update_ref(name, commit_id, *, expected)` | Compare-and-swap (`commit_id=None` deletes); `RefConflictError` if the ref does not hold `expected`. Names that differ only in letter case cannot coexist (`InvalidValueError`). |
| `publish(name, snapshot, *, base, implied_nodes=False, resolve=None, check=None, times="keep")` | Store and move the ref from `base`; replays the snapshot's own commits on a moved tip (concurrent changes combine like `merge`; for RDF, pass `implied_nodes=True`). `resolve` [settles conflicts](semantics.md#settling-conflicts), and `check(version)` sees each version before it becomes the tip and can refuse it ([checks](semantics.md#repositories)). `times="move"` gives a replayed commit that is too early the time of its new parent, instead of a `TimeOrderError` ([times of several writers](semantics.md#repositories)). `RefConflictError` if the ref was deleted meanwhile. |
| `update(name, edit)` | `edit(tip) -> Snapshot`, re-run when the ref moved meanwhile: serializable updates. |
| `transaction(name, *, message="", timestamp=None, directed=None, multigraph=None, implied_nodes=False, resolve=None, check=None, times="keep")` | Context manager yielding a `Graph` at the tip; commits and publishes on a normal exit (`.snapshot` is the result), with `resolve`, `check` and `times` as for `publish`. `directed` and `multigraph` choose the graph for a ref that does not exist yet. |
| `push(remote, name)`, `fetch(remote, name)`, `pull(remote, name)`, `clone_to(path)`, `Repository.clone_from(remote, path, *, lock_timeout=10.0)` | Replication with another `Repository` or a `RemoteRepository`, fast-forward only (`NotFastForwardError`: merge or rebase, publish, push again). Cloning into a repository that exists checks every ref before it moves the first ([details](semantics.md#repositories)). |
| `serve(host="127.0.0.1", port=0, *, token=None, read_token=None, tokens=None, check=None)` | Serve the repository over HTTP from background threads; returns a `RepositoryServer`. The host must not be empty. `read_token` allows reading only, and `tokens` maps the names of users to tokens of their own; `check(push)` is called before a client moves a ref and [refuses](semantics.md#a-server-that-checks-what-is-pushed) with a `ValueError` or a `ChronographError`; `GET /healthz` tells without a token whether the server is ready. |
| `verify(*, commit_id=None, unreachable=False, progress=None)` | Read and check every commit that a ref (or `commit_id`) reaches, and change nothing. Returns a `VerifyReport`: `ok`, `intact` (a number), `missing` (commit IDs), `damaged` (commit ID to what is wrong), `refs` (ref to the commits it lacks), `damaged_refs` (ref to what is wrong with it), `files` (damaged files from which no commit is lost, to what is wrong). `progress(n)` is told how many were looked at ([details](semantics.md#check-and-repair)). |
| `repair(source, *, progress=None)` | Put back what `verify` finds and `source` has intact: a `Repository`, a `RemoteRepository` or a `Snapshot`. Returns a `RepairReport`: `mended` (commit IDs), `files` (names of the damaged files that were replaced) and `left`, the `VerifyReport` afterwards. |
| `gc(*, keep_commits=(), min_age_seconds=3600.0, dry_run=False, progress=None)` | Delete the commits that no ref reaches, while others go on reading and writing. Returns a `GcReport`: `removed` (commit IDs), `freed_bytes`, `reachable`, `recent`, `left_in_packs`, `loose` (commits in files of their own), `temporary_files`, `dry_run` ([what stays](semantics.md#garbage-collection)). |
| `pack(*, min_age_seconds=3600.0, progress=None)` | Move the commits that have files of their own into a pack, and join packs so that their number stays small, while others go on reading and writing. Returns a `PackReport`: `packed` (commits), `joined` and `packs` (packs), `left` (files that could not be deleted) ([when and why](semantics.md#packs-for-long-histories)). |
| `compact_ref(name, *, keep_last=0)` | Shorten the history of a ref to a root and the last `keep_last` commits, which get new commit IDs; returns the new tip. |
| `forget()` | Drop the versions the handle remembers (it continues their lineages when loading), and what it knows of packs. |

Repositories pickle by path. Use `publish` (or `transaction`) when concurrent changes should
combine and `update` when a change depends on everything before it.

`RemoteRepository(url, *, token=None, timeout=30.0, context=None)` is a repository served by `serve`
(`http://host[:port][/prefix]`, or `https://` if a proxy with TLS is in front of it, with an `ssl.SSLContext`
as `context` or that of `ssl.create_default_context()`; `url`, `timeout` properties; `refs()`, `get_ref(name)`, `commit_id in remote`); it pickles
with its URL, token (in plain text: treat the pickle like the token) and timeout, but not with a `context`.
`copy.copy` and `copy.deepcopy` make one with the same `context` and connections of its own.
It keeps up to four connections open for the next requests within 10 seconds, until the object goes.
`RepositoryServer` has `url`, `address` (`(host, port)`), `running`, `stop()` (stops accepting
connections and closes idle ones), `drain(timeout=30.0)` (stops, then waits for the requests being executed; returns
whether they all completed) and `wait(timeout=None)` (returns whether the server stopped; Ctrl+C
interrupts it) and stops when a `with` block ends. A `Push`, the argument of the `check`, has `name` (the ref), `held`
(a `Snapshot` or `None`), `pushed` (a `Snapshot`) and `user` (whose token of `tokens` it was, or `None`); it is
immutable. A process that ends without `stop()` waits for the checks that are running, as Python waits for its own
threads that are no daemons, then up to 5 seconds for the replies; Ctrl+C ends the wait, and other pushes fail. It does
not wait for daemon threads in an `https://` request.
On a server machine,
`CHRONOGRAPH_TOKEN=... python -m chronograph serve /data/graphs --host 0.0.0.0 --port 9000` serves
a repository (`--init` creates it; the first output line is the URL). On Ctrl+C, SIGTERM or,
on Windows, Ctrl+Break or console close, it waits up to 30 seconds for requests in progress
to finish. Windows may end the process sooner on console close.
`--user-token-env ann=ANN_TOKEN` gives a user a token of their own, as `tokens` does, and can be given several times; what
the command tells of a refused push names the user.
It refuses to start (status 2) when `--token-env`, `--read-token-env` or `--user-token-env` names a variable
that is not set, when a token is empty, has spaces or is given twice, and on addresses that other machines can reach when there
is no token, unless `--allow-no-token` is given. `python -m chronograph gc /data/graphs` deletes
the commits that no ref reaches, also while the server runs; `--dry-run` only says what it would
delete. The server has no TLS: put [a proxy with TLS](semantics.md#a-proxy-with-tls-in-front-of-a-server) or
an SSH tunnel in front of servers reachable from untrusted networks ([protocol and limits](format.md#replication-protocol)).

### Repository commands

Run `python -m chronograph` followed by a command below. `REPO` is a local repository directory.
Only `init`, `clone` and `serve --init` create one. A version is a ref name or a full commit ID
(a ref of that name wins). Put options first and use `--` before names starting with a hyphen,
for example `python -m chronograph branch --delete graphs -- -trial`.

| Command | Result |
|---|---|
| `init PATH` | Create or open the repository and print its path. |
| `refs REPO` | List names and commit IDs in name order. |
| `log REPO VERSION [--limit N] [--after VERSION]` | Commit ID, timestamp (`-` if absent), merged commit if any, and message. Newest first as in a limited `Repository.log`, parent before merged side, even without a limit. Zero prints nothing. Give the last ID printed to continue; use the same tip ID for `VERSION` across pages. |
| `show REPO VERSION [--text]` | Node and edge counts, or the lines `text` would print for the exported snapshot. |
| `diff REPO A B` | Removed (`-`) and added (`+`) lines, just as for `diff OLD NEW` on snapshot files. |
| `branch REPO NAME [VERSION]` | Create a ref at a version (default `main`); never replace an existing name. |
| `branch --delete REPO NAME [VERSION]` | Delete only if the ref still holds the given version, or the ID read at the start of the command. |
| `compact REPO REF --yes [--keep-last N]` | Keep a root and the last N commits (default zero). This can change **all commit IDs**; without confirmation nothing changes. Other refs stay put. Use `gc` separately to reclaim space. |
| `import REPO REF FILE [--allow-empty] [--message TEXT] [--timestamp N]` | Commit the difference from the tip, or start a history. Refuse to overwrite a concurrent change. Read snapshots by their header, keeping the message and timestamp unless overridden. Timestamps cannot go backwards. Read RDF by extension (`--format` and `--base` as for `text`), using `rdf.load_into`, not append. |
| `export REPO VERSION FILE` | Write a snapshot (`.chrono`) or RDF by extension. Override with `--format snapshot` or an RDF format. `rdf.serialize` refuses content the format cannot represent. |
| `clone FROM TO` | Copy every ref and its history and print the local path. List the source refs before creating `TO`. |
| `push REPO REMOTE [REF ...]` | Fast-forward the named remote refs, by default all names in `REPO`. |
| `fetch REPO REMOTE [REF ...]` | Copy objects and print the fetched IDs **without moving refs**. Default: all names in `REMOTE`. |
| `pull REPO REMOTE REF` | Fetch and fast-forward one local ref. |
| `serve REPO` | Serve over HTTP as described above; `--shapes FILE` [refuses](semantics.md#a-server-that-checks-what-is-pushed) pushed graphs that do not conform to SHACL shapes, and `--help` lists the options. |
| `gc REPO [--dry-run]` | Report what was or would be deleted; `--keep VERSION` and `--min-age SECONDS` protect histories and recent objects. |
| `pack REPO` | Move commits into few files; print how many. `--min-age SECONDS` leaves recent ones as they are. |
| `verify REPO [--commit VERSION]` | Check every commit that a ref (or `VERSION`) reaches, or with `--unreachable` all that are stored; print what is `missing` or `damaged`, the refs concerned and damaged refs. |
| `repair REPO REMOTE` | Put back what `verify` finds and `REMOTE` has; print what was `mended` and what is still wrong. |

If the graph is already at the tip, `import` prints `nothing changed` and succeeds without a commit,
even if the message or timestamp differs. Use `--allow-empty` to commit anyway. With `--json`,
`changed` says whether a commit was made and `commit_id` is the new or unchanged tip.

`FROM` and `REMOTE` are paths, `http://` or `https://` URLs. For `clone`, `push`, `fetch`, `pull` and `repair`,
`--timeout SECONDS` sets the HTTP timeout (default 30), and `--ca-file FILE` names the certificates (PEM) of the authorities to
trust for an `https://` URL instead of those of the system. If the server asks who the client is, `--cert FILE`
names the certificate of the client and `--key FILE` its private key (PEM), which can
also be in the file of the certificate. All these options are errors for a path, and those with certificates
for `http://`, too. For `http://`, use only a trusted endpoint: the
client sends `CHRONOGRAPH_TOKEN` if set, or the variable named by `--token-env NAME`, as for
`serve`. Never pass the token itself. Multiple pushes or fetches run one ref at a time; earlier
successes stand if a later one fails.

Output is UTF-8. Add `--json` to the commands above except `serve` for one object per line:
`path` for init and clone, `name` and `commit_id` for refs and ref operations (`deleted` too for
branch), `file` and `commit_id` for export, the five `CommitInfo` fields for log, `nodes` and
`edges` for counts, `line` for each text or diff line, the `GcReport` fields for gc, the `PackReport` fields for pack, or the `VerifyReport` fields
for verify and repair (which has `mended` and `mended_files`, too).
Success exits with 0, an operation that failed with 1, invalid arguments with 2. (That a ref of
the other repository cannot stand beside one of this repository, such as `MAIN` beside `main` or `a` beside `a/b`, is
a failure, not an invalid argument.) `verify` and `repair` exit
with 1 if something is wrong at the end. For `diff`,
1 means different and 2 means an error.
Ctrl+C ends a command without a message: on POSIX by the signal itself, which a shell reports as 130 and which stops a
script, too, and with 130 on Windows. (`serve` completes its requests instead.)

Start with `in.nt` containing the line `<urn:s> <urn:p> "Kyoto" .` in an empty directory:

```bash
python -m chronograph init origin
python -m chronograph import origin main in.nt
python -m chronograph clone origin copy
python -m chronograph branch copy trial
python -m chronograph push copy origin trial
python -m chronograph refs origin --json
python -m chronograph export copy trial saved.chrono
python -m chronograph import copy main saved.chrono
python -m chronograph diff copy trial main
python -m chronograph push copy origin main
python -m chronograph fetch copy origin
python -m chronograph pull copy origin main
python -m chronograph log copy main --limit 2
python -m chronograph show copy main --text
python -m chronograph branch --delete copy trial
python -m chronograph compact copy main --yes
python -m chronograph export copy main out.nt
python -m chronograph gc copy --dry-run
```

## Errors

All errors raised for invalid operations derive from `cg.ChronographError` **and** from the
built-in exception that matches, if there is one:

| Class | Built-in base | Raised for | Details |
|---|---|---|---|
| `NotFoundError` | `KeyError` | base of the three below | |
| `NodeNotFoundError` | `KeyError` | unknown node | `.node`, `args[0]` |
| `EdgeNotFoundError` | `KeyError` | unknown edge | `.edge`, `args[0]` |
| `AttributeNotFoundError` | `KeyError` | removing an attribute that is not set | `.node` or `.edge`, `.key` |
| `InvalidValueError` | `ValueError` | base of the classes below; invalid `policy` / `direction`, PageRank parameters, change sets that do not compose, `source == sink`, a `None` attribute, attribute values nested more than 32 levels | |
| `InvalidNodeIdError` | `ValueError` | empty node ID | |
| `InvalidWeightError` | `ValueError` | negative weight | |
| `NodeExistsError`, `EdgeExistsError` | `ValueError` | adding an existing node / edge | `.node` / `.edge` |
| `ParallelEdgeExistsError` | `ValueError` | `add_parallel_edge` with a key the pair already has (an `EdgeExistsError`) | `.edge`, `.key` |
| `ParallelEdgeNotFoundError` | `KeyError` | a parallel edge key the pair does not have (an `EdgeNotFoundError`) | `.edge`, `.key` |
| `DuplicateNodeError`, `DuplicateEdgeError` | `ValueError` | repeated element in a batch or change set | `.node` / `.edge` |
| `DuplicateAttributeError` | `ValueError` | repeated attribute of one element in a batch or change set | `.node` or `.edge`, `.key` |
| `LineageError` | `ValueError` | unrelated lineages; `at` to an ancestor or sibling; a version that the snapshot's history does not contain (`ancestor`, `amend`, `revert`) | |
| `SourceMissingError` | `ValueError` | `at` to a version without the index root | `.node` |
| `SinkMissingError` | `ValueError` | `MaxFlow.at` to a version without the sink | `.node` |
| `IndexMismatchError` | `ValueError` | `diff` of indexes with different roots, directions or sinks; `changes` between versions of different queries, programs, validations or reasoners | |
| `GraphKindError` | `ValueError` | operation defined only for the other graph kind (directed or undirected, simple graph or multigraph); `diff_by_content` across kinds | |
| `NotAcyclicError` | `ValueError` | cycle in `topological_sort` | `.cycle` |
| `NegativeCycleError` | `ValueError` | cycle of negative cost in the Bellman–Ford and Johnson functions | `.cycle` |
| `SnapshotFormatError` | `ValueError` | invalid serialized data | |
| `QuerySyntaxError` | `ValueError` | malformed query text (an `InvalidValueError`) | `.position` |
| `RdfSyntaxError` | `ValueError` | a malformed [RDF](rdf.md) document, or bytes that are not UTF-8 (an `InvalidValueError`) | `.line`, `.column`, `.offset` |
| `MergeConflictError` | `ValueError` | conflicting change set or merge | `.conflicts` |
| `ReplayConflictError` | `ValueError` | a commit that does not apply during `rebase` or `amend` (a `MergeConflictError`) | `.version_id`, `.conflicts` |
| `TimeOrderError` | `ValueError` | a commit earlier than its parent: a decreasing timestamp, or a replay in `publish`, `transaction` or `rebase` without `times="move"` | `.version_id` (`None` for a new commit), `.timestamp`, `.parent_time` |
| `NotConnectedError` | `ValueError` | an algorithm-library measure that needs a connected (strongly connected) graph | |
| `ConvergenceError` | `RuntimeError` | an iteration of the algorithm library that misses its tolerance within `max_iter`, a PageRank index build that cannot certify its tolerance, an exact optimization that needs more than `max_pivots` or `max_nodes`, or a community search that needs more than `max_moves` | `.iterations` (the limit; for a PageRank index, the pushes); for an [integer program](linear-programming.md#limits) `.best_objective`, `.best_x` and `.bound`, for a community search `.best_communities`, otherwise `None` |
| `LimitExceededError` | `OverflowError` | weight above `2**64 - 1`, attribute integer or timestamp outside 64 bits, any numeric argument outside the range of its type (a negative size, limit or `seed`, a `port` above 65,535, an `int` too large for a `float`), distance or size overflow, too many IDs, RDF canonicalization past its work limit, a dense matrix that does not fit into memory, a transfer of more than 2²⁴ commits between repositories | |
| `RepositoryError` | `OSError` | a path that is not a repository, a file-system failure, an unreachable `RemoteRepository` or a wrong token | `errno` when the OS supplies an error code |
| `RepositoryLockedError` | `TimeoutError` | a ref lock held longer than `lock_timeout` (a `RepositoryError`) | |
| `CommitNotFoundError`, `RefNotFoundError` | `KeyError` | a commit or ref the repository does not have | `.commit_id` / `.name` |
| `RefConflictError` | `ValueError` | a ref compare-and-swap whose expectation failed | `.name`, `.expected`, `.actual` |
| `NotFastForwardError` | `ValueError` | `push`, `pull` or `clone_to` onto a diverged ref | `.name`, `.current`, `.new` |
| `PushRejectedError` | `ValueError` | a `push` that the `check` of the server refused | `.name`, `.reason` |
| `ComputationCancelledError` | `RuntimeError` | a call that a [`cancellation`](#stopping-long-calls) stopped | `.timed_out` |
| `ComputationTimeoutError` | `TimeoutError` | the same when its time was up (a `ComputationCancelledError`) | `.timed_out` |

Wrong argument types (including unsupported attribute values and non-`str` attribute keys) raise
the built-in `TypeError`. Node IDs, attribute keys and values, messages and query text must be
encodable as UTF-8: a `str` with a lone surrogate (as `errors="surrogateescape"` decoding
produces) raises the built-in `UnicodeEncodeError`, in membership tests (`has_node`, `id in g`,
`id in s`) too, while `in` returns `False` for anything that is not a `str`. A failed call never
changes anything.

```python
try:
    base.weight("Tokyo", "Kyoto")
    raise AssertionError("expected NodeNotFoundError")
except cg.NodeNotFoundError as exc:
    assert exc.node == "Kyoto" and isinstance(exc, KeyError)
```

## Typing

The stubs describe every member precisely. `chronograph.typing` has the names that your own
annotations need: the literal types of arguments and results (`Policy`, `Direction`, `Mode`,
`ColoringStrategy`, `TspMethod`, ...), a `TypedDict` for the `stats` of every index and exact solver
(`PathsStats`, `FlowStats`, `DatalogStats`, ...), the steps of an explanation (`DatalogStep`) and the
tables that `from_arrow` reads (`ArrowStream`). The annotation of a number says what can stand for it: an
object with `__index__` where it is `SupportsIndex`, as for sizes, seeds, positions and weights, one with
`__float__` as well where it is `FloatInput`, and nothing else where it is `int`. So the
numbers of NumPy pass a type checker wherever the library takes them. What it returns is an
`int`, a `float` or a `Fraction`.
`import chronograph` does not import it. `cg.AttrValue` / `cg.AttrInput` describe attribute values as
returned and as accepted:

```python
from chronograph.typing import PathsStats, Policy


def label(snapshot: cg.Snapshot, node: str) -> cg.AttrValue | None:
    return snapshot.node_attr(node, "label")


def follow(paths: cg.Paths, target: cg.Snapshot, policy: Policy) -> PathsStats:
    return paths.with_policy(policy).at(target).stats
```

`examples/typed_consumer.py` is checked with `mypy --strict` against the installed wheel in CI,
and `mypy.stubtest` compares the stubs with the compiled module. The annotations of the functions,
methods and properties that are written in Python also resolve at run time
(`typing.get_type_hints`), with or without NetworkX, PyArrow and rdflib.

## Threads and the GIL

Snapshots, indexes and diffs are immutable and shareable. Calls on one `Graph` from several
threads are serialized by an internal lock. Long native work runs with the interpreter detached,
so other Python threads keep running. The extension supports free-threaded CPython (3.14t, 3.15t)
without re-enabling the GIL. The algorithm library's closeness, harmonic and betweenness
centralities use several native threads on large inputs; set `CHRONOGRAPH_NUM_THREADS=1` (or
another cap) before the first such call to limit them, for example in a process pool. See
[semantics](semantics.md#threads).

## Stopping long calls

Ctrl+C stops a call in the main thread, whatever it computes: `KeyboardInterrupt` comes out of it
after a fraction of a second. (Handlers of other signals run in the middle of a call too, and what
they raise ends it.) `cancellation` stops the calls of a `with` block when their time is up:

```python
try:
    with cg.cancellation(timeout=0.0):       # seconds, together for all calls in the block
        cg.algorithms.betweenness_centrality(base)
    raise AssertionError("expected ComputationTimeoutError")
except cg.ComputationTimeoutError as exc:    # also a TimeoutError
    assert exc.timed_out
```

A `CancellationToken` stops them from another thread, for example when the client of a server has
gone away. One token can hold for any number of blocks and threads:

```python
import threading

token = cg.CancellationToken()
answers = []


def answer(query: str) -> None:
    try:
        with cg.cancellation(token, timeout=60.0):
            answers.append(cg.query(base, query).rows)
    except cg.ComputationCancelledError as exc:
        answers.append("too slow" if exc.timed_out else "nobody waits for it")


token.cancel()                               # by any thread, before the call or during it
worker = threading.Thread(target=answer, args=("MATCH (a), (b), (c) RETURN count(*)",))
worker.start()
worker.join()
assert answers == ["nobody waits for it"]
```

- **All or nothing.** There is no partial result, and graphs, snapshots and indexes are as they were
  before the call. That goes for statements too: a `Graph` that `execute`, a SPARQL update or a
  document was changing has none of their changes. A `Repository.transaction` that was stopped while
  it published leaves the edits of its `Graph` uncommitted. Whatever was computed is computed again
  by the next call that needs it.
- **The last moment.** A call looks for Ctrl+C once more directly before it changes a graph or moves a
  ref. If you press it after that, in the last moment of the call, the change is made, and
  `KeyboardInterrupt` comes out of a call that has just done its work. The same goes for an edit, which
  finishes. If it matters, look at the graph (`uncommitted`) or the ref before you run the call again.
- **What is not stopped.** Edits and commits of a `Graph` finish once they have begun, and a block that
  is over its time does not refuse them, however many arguments there are to read. Only if another thread
  is using the same `Graph` just then, the wait for it is given up, and the edit is not made. (`from_edges` and
  the other importers are stopped, and read nothing more from an iterator or a stream then.) Python
  code runs on: a `cancellation` only looks at calls into Chronograph. A call that takes no time,
  such as the one for a weight, a small attribute or a few neighbors, may give its answer all the same.
- **Where a block holds.** For the code in it and the functions that this calls, in the asyncio task
  that it is part of, and with `asyncio.to_thread`. A thread that you start needs a block of its own
  with the same token. (On free-threaded CPython, new threads inherit the blocks around them, like
  every other context variable.)
- **Blocks nest,** and a call stops for each of those around it. `with ... as token` gives a token
  for the block alone. While the block runs, the token stands for the blocks around it, too, so a
  helper that opens a block with it stops with all of them, in this thread or another one.
- **asyncio.** `asyncio.run` turns the first Ctrl+C into a cancellation of the main task, which that
  notices at its next `await`. A native call in the event loop goes on until then, or until a second
  Ctrl+C. Long calls belong into `asyncio.to_thread` with a `cancellation` around them.

[Semantics](semantics.md#cancellation) has the guarantees, also those of repositories, and the
functions of Rust. How long other libraries go on after Ctrl+C:
[measured](alternatives.md#a-computation-that-takes-too-long).
