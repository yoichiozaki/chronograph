# Semantics

This document is the behavioural contract of Chronograph 0.5. The Rust crate
(`chronograph-core`) and the Python package (`chronograph`) implement the same semantics. Python
names are used below; the [Python guide](python-api.md) describes the members, the
[API reference](https://yoichiozaki.github.io/chronograph/docs/reference/chronograph.html) has every signature and the
[Rust API docs](https://yoichiozaki.github.io/chronograph/rustdoc/chronograph_core/index.html) the
Rust equivalents. The error table at the end maps every core error to its Python exception.

## Identifiers

- Node IDs are nonempty strings (Python `str`, Rust UTF-8 `&str`). They are compared exactly,
  byte for byte: no Unicode normalization, case folding or locale rules (`"e\u0301"` and `"é"`
  are different nodes). Every sorted list is in UTF-8 byte order.
- The empty string is not a valid ID (`add_node("")` raises `InvalidNodeIdError`); lookups of `""`
  behave like any unknown ID (membership tests return `False`, lookups raise `NodeNotFoundError`).
- Nodes are never created implicitly: `add_edge` on a missing endpoint raises `NodeNotFoundError`.
- Internally every lineage interns IDs to dense handles. A handle always denotes the same ID in
  every version of the lineage (siblings included), so comparisons between versions are
  comparisons of external IDs. Handles are not exposed. A handle is given to another ID only if
  no version ever had it: when the edit that interned its ID failed.

## Graphs, workspaces and snapshots

- `Graph(directed=True)` creates a **workspace** that starts a new **lineage**. Directedness is
  fixed for the lineage.
- Directed graphs: `(u, v)` and `(v, u)` are different edges. Undirected graphs: the unordered pair
  is one logical edge, reachable from either endpoint; output lists it once with `u <= v`.
- Self-loops are allowed and count as one edge (`edge_count`, `edges()`, `neighbors()` and the
  degrees list them once). A graph is **simple** by default: adding an existing edge raises
  `EdgeExistsError`. A **multigraph** (`Graph(multigraph=True)`) holds keyed parallel edges
  instead (see [multigraphs](#multigraphs)).
- Weights are exact integers in `0..=2**64-1`. Distances are exact (checked 128-bit arithmetic,
  returned as Python `int`); unreachable is `None`, never a sentinel number.
- Single edits: `add_node`, `remove_node` (also removes every incident edge),
  `add_edge(u, v, weight=1)`, `remove_edge`, `set_weight`. Atomic batches: `add_nodes(ids)`,
  `add_edges(triples)`, `remove_nodes(ids)`, `remove_edges(pairs)`, `set_weights(triples)` and
  `apply_diff(diff)` (see [changes and merges](#changes-and-merges)). All return `None`.
  Setting a weight that the edge has already is an edit without an effect: the next version shares
  the storage of the edge with its parent, and their diff does not have it.
- Statements: `execute(graph, text, params)` applies a statement of the
  [query language](query.md#changing-a-workspace) (`CREATE`, `MERGE`, `SET`, `REMOVE`,
  `DELETE`) as one atomic, deterministic edit and returns its rows and counters.
- **Atomicity.** Every failing call leaves the workspace and its pending change set exactly as
  before. Batches are validated completely before anything is applied: every element must be
  valid and appear once (for undirected graphs, once in either orientation), and the error
  reported is the **first one in input order** (for example, in `remove_edges` the first pair whose
  endpoint is missing, whose edge is missing, or that repeats an earlier pair). In Python the
  iterable is consumed first, so an exception raised by a generator midway also leaves the graph
  unchanged.
- Re-adding a removed node creates an isolated node; removed edges are never resurrected.
- `commit(message="")` freezes the workspace into an immutable **snapshot**, makes it the
  workspace's parent and returns it. Every commit, including an empty one, gets a new version ID.
- `Snapshot.branch()` returns a new independent workspace starting at exactly that version. It is
  `O(1)` and shares all storage with the snapshot. Edits never leak into the parent or siblings.
- Only snapshots are algorithm inputs; passing a `Graph` where a `Snapshot` is required raises
  `TypeError` (Python) or does not compile (Rust).
- A snapshot stays fully readable after the workspace and every other handle are dropped.
  Snapshots, indexes and diffs are immutable and thread-safe.
- **Results belong to the caller.** Every list and dict that a method or property of a snapshot,
  index, diff, exact optimization result or error returns is new: changing it never changes the
  object, nor what the next reader gets. (So a property such as `StandingQuery.result` or
  `LinearProgramResult.x` copies on every access: keep its value when a loop reads it.)
  A result that is plain data (a dataclass or named tuple such as `QueryResult`, `PageRankResult`
  or `ontology.Integration`) is made for each call, and the library keeps no reference to it.

### Reading a snapshot

| Member | Meaning |
|---|---|
| `version_id` | Opaque string, unique within the lineage and within the process while the lineage lives. Derived from a process-local lineage counter and a per-lineage commit sequence, never from wall-clock time; not stable across processes and not serialized. |
| `parent_id`, `message`, `directed`, `node_count`, `edge_count`, `depth` | As named; `parent_id` is `None` for a root, `depth` counts commits from the root. |
| `has_node(id)`, `has_edge(u, v)`, `id in snapshot` | `False` for unknown IDs (and, for `in`, for non-`str` values). |
| `weight(u, v)` | `NodeNotFoundError` / `EdgeNotFoundError` if missing. |
| `nodes()`, `edges()`, `iter(snapshot)`, `len(snapshot)` | Sorted lists (`edges()` by `(u, v)`); iteration yields node IDs in that order; `len` is the node count. |
| `neighbors(u)`, `predecessors(u)` | Outgoing / incoming `(id, weight)` pairs sorted by ID (both are the incident edges for undirected graphs). |
| `out_degree(u)`, `in_degree(u)` | Number of outgoing / incoming arcs (both the number of incident edges if undirected). |

A `Graph` workspace answers `has_node`, `has_edge`, `weight`, `node_count`, `edge_count`,
`len(g)` and `id in g` for its working state; commit to read anything else.

## Attributes

Nodes and edges can carry **attributes**: maps from string keys to values, versioned with the
graph (diffs, merges, histories, serialization and digests include them).

- **Values** are `bool`, `int` (64-bit signed: `-2**63..=2**63-1`, otherwise
  `LimitExceededError`), `float` (64-bit), `str`, lists and maps with `str` keys, nested at most
  32 levels (a scalar has depth 0). In Python, sequences (`list`, `tuple`, `range`, `array.array`,
  ...) are stored as lists of their elements and mappings as dicts; reads return `list` and `dict`.
  `bytes`, `bytearray` and `memoryview` are not attribute values.
  Other types raise `TypeError`. Rust: `Value` and `Attrs`.
- **No null attributes.** `None` may appear inside lists and maps, but an attribute itself is
  never null: setting one to `None` raises `InvalidValueError` (remove it with `del_node_attr`
  instead). So wherever attributes appear as before/after pairs (diffs, conflicts, histories),
  `None` means *not set*.
- **Exact, typed equality.** `1`, `1.0` and `True` are three different values, and floats compare
  by bit pattern (`NaN` equals itself, `0.0` differs from `-0.0`); both round-trip exactly. Setting
  an attribute to its current value is no change.
- **Editing a workspace.** `add_node(id, attrs)` and `add_edge(u, v, weight, attrs)` create an
  element with attributes atomically. `set_node_attr(id, key, value)`, `del_node_attr(id, key)`
  (`AttributeNotFoundError` if it is not set), `update_node_attrs(id, mapping)` and the batch
  `set_node_attributes({id: {key: value}})` edit nodes; `set_edge_attr(u, v, key, value)`,
  `del_edge_attr`, `update_edge_attrs` and `set_edge_attributes({(u, v): {key: value}})` edit
  edges (`(v, u)` names the same undirected edge). Batches are atomic and report the first error in
  input order; naming the same attribute of the same element twice raises
  `DuplicateAttributeError`. `node_attrs(id)` and `edge_attrs(u, v)` read the working state.
- Removing a node or an edge removes its attributes; re-adding it starts without any.
- **Reading a snapshot.** `node_attrs(id)` / `edge_attrs(u, v)` return a new dict (empty if none);
  `node_attr(id, key, default=None)` / `edge_attr(u, v, key, default=None)` return one value;
  `nodes(data=True)` / `edges(data=True)` return `(id, attrs)` pairs / `(u, v, weight, attrs)`
  quadruples; `has_attributes` tells whether any node or edge has one. Missing elements raise
  `NodeNotFoundError` / `EdgeNotFoundError`.
- **Storage.** Attribute maps are immutable and shared between versions: an edit replaces the map
  of the edited node (or the edge-attribute bucket of one endpoint) and shares everything else, so
  branching stays `O(1)` and unchanged maps are never copied. A batch (including removing nodes
  with their edges and attributes, and loading a snapshot) rebuilds each touched edge-attribute
  bucket once.
- Weights stay separate from attributes: weights are the exact integers the indexes use;
  attributes hold free-form data such as labels, float costs or timestamps.

## Multigraphs

`Graph(directed=..., multigraph=True)` starts a **multigraph** lineage (Rust
`Graph::new_multi`): between two nodes (an ordered pair if directed, an unordered one otherwise)
any number of **parallel edges**, each with a `str` key unique for its pair, its own weight and
its own attributes. Multigraph-ness is fixed for the lineage like directedness.

- **Editing.** `add_parallel_edge(u, v, weight=1, attrs=None, *, key=None)` returns the key:
  `key`, or if `None` the number of parallel edges of the pair, increased until unused, as a
  decimal string (NetworkX's rule). `add_parallel_edges(edges)` adds `(u, v, key, weight)` or
  `(u, v, key, weight, attrs)` items atomically and returns their keys in input order: the
  edges and keys of adding one after the other (a key of `None` is automatic), with the first
  invalid item in input order as the error. `set_parallel_edge(u, v, key, *, weight=None,
  attrs=None)` replaces the weight and/or the attributes; `remove_parallel_edge(u, v, key)`
  removes one.
  Errors: `ParallelEdgeExistsError` (an `EdgeExistsError`, `.key`), `ParallelEdgeNotFoundError`
  (an `EdgeNotFoundError`, `.key`), `NodeNotFoundError`, and the attribute rules (values nest at
  most 30 levels inside a parallel edge). `remove_node` removes the node's parallel edges.
- **The projection.** Every read, index and algorithm sees one edge between two nodes exactly
  when at least one parallel edge connects them, weighted by the **smallest** parallel weight:
  `edges()`, `weight`, `neighbors`, degrees, `sssp`, `connectivity`, `max_flow` and the whole
  [library](library.md) work on it, which gives the usual multigraph results for paths,
  reachability and structure. `parallel_edges(u=None, v=None, *, data=False)`,
  `parallel_edge(u, v, key)`, `parallel_edge_count` and `parallel_edge_history(u, v, key)` read
  the parallel edges themselves. The library's real-valued costs take the cheapest parallel edge
  (its cost attribute, or its own weight without one), and temporal paths and `time_window` use
  the contacts of every parallel edge.
- **Representation.** The projected edge's attributes are its parallel edges: key ↦ record
  `{"attrs": {...}, "weight": w}` (`w` above `2**63 - 1` as a decimal string). `edge_attrs`,
  `edges(data=True)`, diffs and histories show these records, so diffs, merges, histories,
  serialization, digests and repositories cover parallel edges without special cases. The
  single-edge methods that edit edges (`add_edge`, `set_weight`, `remove_edge`, `set_edge_attr`
  and their batches) raise `GraphKindError` on multigraphs, and the parallel-edge methods raise it
  on simple graphs.
- **Changes and merges.** A change set applied to a multigraph (`apply_diff`, `merge`, `rebase`,
  `amend`, `revert`) applies its parallel-edge records with the three-way rule, key by key, and
  then recomputes the projected edges from the result. Parallel edges added, changed or removed on
  different sides therefore merge cleanly; different changes to the same parallel edge conflict
  (`"attribute"` conflicts naming the edge and key), as does a new parallel edge at a node the
  other side removed (`"node_in_use"`), unless [nodes are implied by their
  edges](#nodes-implied-by-their-edges). A change set whose edge changes are not accompanied by
  record changes of the same pair, or whose edge attributes are not records (a record's own
  attributes follow the attribute rules, so none of them is `None`), raises `InvalidValueError`.
- **Cost.** The parallel edges of a pair are one persistent map, which an edit of the pair copies.
  A batch copies it once, however many parallel edges it adds; adding `k` of them one at a time
  copies it `k` times.
- NetworkX `MultiGraph` / `MultiDiGraph` convert both ways (keys become strings), and
  `from_edges(..., multigraph=True)` turns every item into a parallel edge. Both import in batches
  of up to 1,000,000 parallel edges, with the keys and errors of adding one after the other.

## Lineage and version history

- A commit has exactly one parent (or none for the root) and any number of children: the versions
  of a lineage form a tree (several of them once `without_history`, below, starts another root).
  Merges (below) create commits with a single parent, too, that also record the version they
  merged. Ancestry, histories, diffs and time travel ignore that record. It tells the next
  [merge](#changes-and-merges) what both sides have in common already, it lets `revert` find the
  commits a merge brought in ([corrections](#corrections-rebase-amend-and-revert)), and a
  [repository](#repositories) stores and copies what it leads to. Commit order is discrete version
  history; Chronograph never reads a clock, but commits may carry caller-supplied timestamps
  (below).
- Each commit stores its **normalized delta** relative to its parent: for each touched node or
  edge, the state before the first edit and after the last edit of that commit. Net-zero edits
  (for example adding and removing the same edge, or setting a weight back) disappear. Freezing
  the state is `O(1)`; normalizing the `p` keys touched since the last commit (net-zero ones
  included) into the sorted delta is `O(p log p)`.
- Two snapshots are in the same lineage if both come from the same first `Graph` (or loaded
  snapshot). Operations across lineages raise `LineageError`.
- `snapshot.history()` lists `(version_id, message)` from the root to the snapshot, oldest first.
  It is metadata only: ancestor graph states are not retained, but `ancestor` rebuilds them (below).
- `a.is_ancestor_of(b)` is true when `a` is `b` or one of its ancestors (false across lineages).
- `common_ancestor(a, b)` returns the version ID of the lowest common ancestor (one of the two if
  one descends from the other). It knows parents only: `merge_bases` ([below](#changes-and-merges))
  follows merges, too.
- `snapshot.node_history(id)` lists every change of one node on the path from the root to the
  snapshot as `(version_id, was_present, is_present)`, oldest first; `edge_history(u, v)` does
  the same for one edge with weights, `(version_id, old, new)`, `None` meaning absent (`(v, u)`
  names the same undirected edge). A node or edge present in the root version appears as a root
  entry `(root_id, False, True)` / `(root_id, None, w)`. Unknown IDs give `[]`. Both
  binary-search the sorted delta of every commit on the path, `O(depth · log k)` for deltas of `k`
  entries, and when no commit changed the element they read its value at the root from this
  version (one lookup, no scan). `node_attr_history(id, key)` and
  `edge_attr_history(u, v, key)` do the same for one attribute, `(version_id, old, new)` with
  `None` meaning not set.
- `snapshot.content_digest()` is the SHA-256 (64 lowercase hex digits) of the canonical content
  encoding ([format](format.md#content-digest)): directedness, sorted node IDs, sorted weighted
  edges and attributes. It depends only on content, so equal graphs in different lineages or
  processes have equal digests, and it is computed once per snapshot. It does not cover the commit
  message, timestamp or history.

### Timestamps and time travel

- `commit(message, *, timestamp=t)` (Rust `Graph::commit_at`) and `merge(..., timestamp=t)` record
  a caller-supplied `int` (any `i64` scale, for example Unix milliseconds) on the commit;
  `snapshot.timestamp` reads it (`None` without one). The **time** of a commit is its timestamp
  or, without one, the time of its nearest timestamped ancestor. Times never decrease along
  history: a timestamp earlier than the parent's time raises `TimeOrderError` (an `InvalidValueError`) and
  leaves the workspace (including its pending edits) unchanged. Programs that publish to one ref at the same
  time can [let the times move](#repositories).
- A snapshot keeps the deltas of its history, and each delta records the state before and after
  every change, so any ancestor can be rebuilt exactly. `snapshot.ancestor(version_id)` returns
  the version `version_id` of this history (itself or an ancestor) as a snapshot of **that same
  version** (same ID and lineage, equal content, bytes and digest): it diffs, merges, branches
  and moves indexes forward like the original. `snapshot.parent()` is the parent version (`None`
  for a root). Rebuilding undoes the commits after the target, newest first, sharing all
  untouched storage: per commit it sorts the changes undone (`O(k log k)` for `k` changes) and
  rebuilds every adjacency and edge-attribute bucket they touch once (of an adjacency list longer
  than 64 entries, only the touched blocks), so the cost also includes the sizes of those buckets
  and the trie paths to the touched nodes. A version of another lineage
  or one not on this history (a sibling) raises `LineageError`.
- `snapshot.as_of(t)` is the newest version of this history whose time is at most `t` (versions
  with no timestamp on their history count as earliest), or `None` if every version is later.
  `snapshot.timeline()` lists `(version_id, timestamp, message)` from the root, oldest first.
- Serialization keeps the timestamp ([format](format.md) version 2); the content digest ignores
  it.

### Endless histories: `without_history`

A snapshot keeps the changes of every commit before it (about 220 bytes for a commit that changes
one weight), so a line of commits that never ends needs ever more memory. `s.without_history()`
returns the same content as the root of a history of its own, in `O(1)` and sharing all storage:

- The new version has its own ID, no parent and `s`'s message. Its timestamp is the time of `s`
  (its own or that of its nearest timestamped ancestor), so times still never decrease.
  `history`, `as_of`, `ancestor`, `revert` and `commit_id` know nothing before it, and content
  present in it counts as added by it, as for every root.
- `s` itself is untouched, and as long as it (or any other version, workspace or index from before)
  is alive, everything up to it can still be opened. When the last one is gone, the old commits are
  freed; the new version does not refer to them. Keeping the last snapshot of each stretch
  therefore keeps exactly those stretches.
- It is still the same lineage. An index **of version `s`** moves to the new version, and to its
  descendants, with `at` as if they were descendants of `s`: the step itself changes nothing and
  costs nothing. For an index of an earlier version the changes in between are not known to the
  new history: `LineageError`, so move indexes along at every cut.
- `diff` and the methods built on it work across the cut. They compare the contents, unless one
  side is `s` itself and the other follows from the new root.
- Versions on both sides of the cut have no common ancestor: `common_ancestor`, `merge`, `rebase`
  and `diff_since_common_ancestor` raise `LineageError`, `is_ancestor_of` is `False`.
- Node IDs that the lineage has ever seen stay in its symbol table
  ([memory retention](#memory-retention)).

### Corrections: rebase, amend and revert

History is append-only: corrections create new commits and leave the original versions as they
were, so the uncorrected and the corrected history can be compared with `diff`. For versions that hold
RDF, pass `implied_nodes=True` to each of the three ([nodes implied by their
edges](#nodes-implied-by-their-edges)). `resolve` [settles](#settling-conflicts) what would be a conflict.

- `rebase(snapshot, onto)` replays the commits of `snapshot` that `onto` does not contain on top of
  `onto`, oldest first: those after the lowest common ancestor of the two, without the ones that
  `onto` has got through a [merge](#changes-and-merges). Each commit's own changes are applied with
  the three-way rule of `apply_diff` and committed with the original message and timestamp. A merge
  is made again, with the same merged version: it brings what the new base does not have of that
  version yet, and decides [as it did](#settling-conflicts). Commits that this version knows are
  nothing new for it when they are replayed. The call returns the new tip (`onto` itself when there
  is nothing to replay).
  `ReplayConflictError` (a `MergeConflictError` with `.version_id` and `.conflicts`) names the first
  commit that does not apply; `TimeOrderError` (`.version_id`, `.timestamp`, `.parent_time`) the first one
  whose timestamp would precede the time of the version that it follows now. With `times="move"` it gets
  that time instead, as in [`publish`](#repositories).
- `amend(snapshot, version_id, changes, message="amend")` corrects an earlier version (the root
  included): a new commit on top of `version_id` applies the change set `changes`, and the later
  commits up to `snapshot` are replayed on it with `rebase`. Every replayed version therefore
  differs from its original exactly by the correction when the two do not interact. The
  correction commit takes the time of `version_id`, so no commit after it is too early.
- `revert(snapshot, version_id, message="revert")` undoes one commit with a new commit on top of
  `snapshot` that applies the inverse of that commit's own changes, `diff(commit, parent)`, with
  the three-way rule (later changes to the same elements are conflicts, `MergeConflictError`). The
  commit must be one that `snapshot` **contains**: `snapshot` itself, an ancestor, or a commit
  that a merge brought in. A merge commit records the version it merged (`theirs`), so the
  contained commits are those reached from `snapshot` by following parents and merge records:
  the ancestors, and recursively every version in the history of a version merged into
  `snapshot` or into one of its ancestors. A commit of another lineage, or one that `snapshot`
  does not contain (a sibling that was never merged, a version merged only into another branch,
  a newer version), raises `LineageError`, whose message names the condition ("version 1:2 is
  neither an ancestor of version 1:3 nor merged into its history"). The root cannot be reverted
  (`InvalidValueError`).
  - **Cost.** Every link leads to an older commit, so the search visits the versions that
    `snapshot` contains that are newer than the commit, newest first and each once, whatever
    the number of merges; then the revert costs what `apply_diff` of the commit's changes costs.
  - **Where the record lives.** It is a part of the merge's commit ID, and a
    [repository](#repositories) stores it, with the history of the merged version. So a merge can be
    taken apart in every process that loads it, also from a copy of the repository: load the tip and
    the commit to undo through one handle, then
    `revert(tip, repo.load(commit_id).version_id)`. The snapshot format has no history and no
    record, and neither has a merge that version 0.4 stored. A commit that came in with such a merge
    is undone with `apply_diff(diff(commit, parent))`, which applies the same change set.

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_nodes(["a", "b", "c"])
base = g.commit("base")
mine, other = base.branch(), base.branch()
mine.add_edge("a", "b", 1)
other.add_edge("b", "c", 1)
theirs = other.commit("theirs")
merged = cg.merge(mine.commit("ours"), theirs, "merge")
undone = cg.revert(merged, theirs.version_id, "undo theirs")    # came in through the merge
assert undone.edges() == [("a", "b", 1)] and undone.parent_id == merged.version_id
stray = base.branch()
stray.add_node("z")
try:
    cg.revert(merged, stray.commit("never merged").version_id)
except cg.LineageError as e:
    assert "neither an ancestor" in str(e)
else:
    raise AssertionError("a commit the snapshot does not contain is refused")
```

## Structural diff

`diff(old, new)` works for any two snapshots of one lineage: ancestor → descendant, the reverse,
siblings, distant cousins and versions separated by
[`without_history`](#endless-histories-without_history). It reports the **net** difference:

- `added_nodes`, `removed_nodes`: final membership only (removing and restoring an ID is no change).
- `added_edges`, `removed_edges`: `(u, v, weight)` triples. Removing a node reports each incident
  edge once (no double counting).
- `weight_changes`: `(u, v, old, new)` for edges present on both sides with different weights.
- `node_attr_changes`: `(node, key, old, new)` and `edge_attr_changes`: `(u, v, key, old, new)`
  for attributes that differ, `None` meaning not set. They are complete: the attributes of added
  and removed nodes and edges are listed too, so a diff restores them when applied or inverted.
- Lists are sorted by ID (attribute changes then by key); undirected edges are reported with
  `u <= v`. `diff(a, a)` is empty and `diff(b, a)` is the inverse of `diff(a, b)`. `len(d)`
  counts all entries; `d.is_empty` is `len(d) == 0`.

It is computed from the deltas on the two paths from the lowest common ancestor, never by
scanning graphs (without a common ancestor, by comparing the contents); see
[algorithms](algorithms.md#structural-diff) for the cost.
`diff_since_common_ancestor(ours, theirs)` is the diff from the lowest common ancestor to
`theirs`. What a merge of `theirs` into `ours` changes is `merge_changes(ours, theirs)`
([below](#changes-and-merges)).

`diff_by_content(old, new)` compares the contents of any two snapshots of the same graph kind,
even from different lineages (for example a snapshot and its reloaded copy): it sorts their node
IDs and merges the sorted node and edge lists in `O(n log n + m)`. If either snapshot has
attributes, add `O(m log(d + 1))` for edge attribute lookups (`d` is the maximum degree)
and the size of the attributes compared. Within one lineage it equals `diff(old, new)`;
`GraphKindError` if one graph is directed and the other is not.

## Changes and merges

(What these rules spare one: [six merges](alternatives.md#merges), done with other tools as well.)

A `Diff` is also a **change set**. `Diff(added_nodes=…, removed_nodes=…, added_edges=…,
removed_edges=…, weight_changes=…, node_attr_changes=…, edge_attr_changes=…)` builds one from
explicit lists (kept in the given order), and diffs pickle. Each entry gives a node's, edge's or
attribute's value *before* and *after* the change (absent or present for nodes; absent or a weight
for edges: `added_edges` go from absent to `w`, `removed_edges` from `w` to absent,
`weight_changes` from `old` to `new`; not set (`None`) or a value for attributes).

`graph.apply_diff(d)` replays a change set on a workspace with the standard **three-way rule**,
per node, per edge and per attribute:

- the workspace already holds the *after* value: nothing to do;
- the workspace holds the *before* value: the change is applied;
- anything else is a conflict.

The result must also be a valid graph: an edge that the change adds or keeps needs both endpoints
(one `missing_endpoint` conflict per missing endpoint), a node the change removes must not keep
incident edges the change does not remove (`node_in_use` conflict), an attribute the change sets
needs its node or edge (`missing_attribute_target`), and a node or edge the change removes must not
keep attributes the change does not remove (`attributes_in_use`: one side changed the element, the
other deleted it). All conflicts are collected first, including independent conflicts of one
element (a removed node can be both `node_in_use` and `attributes_in_use`); if there is any,
`MergeConflictError` lists them (`.conflicts`, each a `Conflict` with `kind`, `edge`, `node`,
`base`, `ours`, `theirs`, `edges`, `key`, `keys`) and the workspace is unchanged. Otherwise every
change is applied. Applying the same change set twice is a no-op the second time. A change set that
names a node, an edge or an attribute twice raises `DuplicateNodeError` / `DuplicateEdgeError` /
`DuplicateAttributeError`, an empty ID `InvalidNodeIdError`. Typical uses: cherry-picking
(`apply_diff(diff(parent, commit))`) and reverting (`apply_diff(diff(commit, parent))`).

Change sets form an algebra over their *before* and *after* values, that is over state
transitions:

- `d.inverse()` swaps them, and `diff(a, b).inverse() == diff(b, a)`.
- `a.then(b, *, directed, multigraph=False)` is the single transition equivalent to `a` followed by `b`. Wherever
  both touch the same node, edge or attribute, `b` must start from the value `a` ends with
  (otherwise `InvalidValueError` names the element); entries that end where they started cancel.
  `directed` states how edges are keyed (`(v, u)` is the edge `(u, v)` when undirected).
  `diff(a, b).then(diff(b, c), directed=…) == diff(a, c)`, and whenever both
  `x.then(y).then(z)` and `x.then(y.then(z))` are defined they are equal. A cancelled entry no
  longer constrains what follows it, so the first can be defined when the second is not.
- By default, multigraph changes must include all projected edge changes, as `diff` does.
  If either input may omit them, use `multigraph=True` (Rust: `then_multigraph`) throughout
  the composition. Each listed edge change must accompany a parallel-edge record change for
  that pair. This mode composes the records and omits all projected edges from the result:
  applying it recomputes them. The result therefore agrees with the direct diff on application,
  not necessarily as a list of entries.

These identities hold for applications that start from every entry's *before* value, such as
`diff(a, b)` applied to `a`: then applying `d` and then `d.inverse()` restores the starting
content, and applying `x.then(y)` equals applying `x` and then `y`. Three-way application to
another workspace skips the entries that already hold their *after* value, so the inverse of the
applied change set can remove content that the application did not create, and a cancelled
entry no longer checks its *before* value. To undo an application on any workspace, keep the
version from before it and apply the inverse of the **actual** change, `diff(before, after)`:

```python
import chronograph as cg

g = cg.Graph()
g.add_node("x")
start = g.commit("start")
patch = cg.Diff(added_nodes=["x", "y"])  # "x" is already present, "y" is not
w = start.branch()
w.apply_diff(patch)  # adds "y" only
applied = w.commit("applied")

undo = applied.branch()
undo.apply_diff(patch.inverse())  # removes "y" and the "x" that was there before
assert undo.commit().nodes() == []

undo = applied.branch()
undo.apply_diff(cg.diff(start, applied).inverse())  # the actual change: "y" only
assert undo.commit().nodes() == start.nodes() == ["x"]
```

`merge(ours, theirs, message="")` is a **three-way merge**: it applies what `theirs` has changed
since the version that both have in common to a branch of `ours` and commits the result, a new
snapshot whose only parent is `ours`. A node, edge or attribute changed on one side only takes
that side's value; one changed identically on both sides is fine; one changed differently on both
sides is a conflict, as is a combination that is not a valid graph. Attributes merge key by key,
so different keys of one element changed on the two sides combine. Merging an ancestor of `ours`
changes nothing; merging a descendant yields the descendant's content. `merge(a, b)` and
`merge(b, a)` have the same content when both succeed.

**What two versions have in common.** The merge commit records `theirs` as the version it merged. A
version *contains* itself, the history of its parent and, for a merge, the history of the version
that it merged. The **base** of a merge is the version that both sides contain and that contains
every other such version. Without earlier merges, that is the lowest common ancestor in the tree.
So a branch can be merged again and again. Each time only what is new comes, a change that one
side alone has made since is no conflict, and what `ours` has undone since stays undone:

```python
import chronograph as cg

g = cg.Graph()
g.add_nodes(["a", "b"])
g.add_edge("a", "b", 1)
main = g.commit("root")
branch = main.branch()
branch.set_weight("a", "b", 2)
first = branch.commit("slower")
main = cg.merge(main, first, "merge the branch")
main = cg.revert(main, first.version_id, "not slower after all")
branch.add_node("c")
second = branch.commit("another node")

assert cg.merge_bases(main, second) == [first.version_id]
changes = cg.merge_changes(main, second)                 # look at a merge before making it
assert changes.added_nodes == ["c"] and changes.weight_changes == []
merged = cg.merge(main, second, "merge the branch again")
assert cg.diff(main, merged) == changes
assert merged.weight("a", "b") == 1                      # nobody has changed it since
slower = cg.revert(merged, main.version_id, "slower after all")
assert slower.weight("a", "b") == 2                      # to have it back, undo the undoing
```

- `merge_changes(ours, theirs)` tells what a merge changes in `ours`, without making it: the change
  set equals `diff(ours, merge(ours, theirs))`. What the merge cannot decide is in it, too, as a
  change from the base, which is not the value in `ours`. So `apply_diff` of it on a branch of
  `ours` gives the content of the merge or raises its conflicts. (`common_ancestor` and
  `diff_since_common_ancestor` follow parents only: after a merge they name an older version, and
  more changes.)
- `merge_bases(a, b)` lists the version that a merge of the two starts from. There can be
  **several**, newest first, none of which contains the others, for example after two branches have
  merged each other at the same time. Then every node, weight and attribute has a base of its own,
  namely what a merge of these versions would give it:
  - As a rule, one of them contains all commits that have changed the element, and its value is the
    base. The older values of the others do not count, but a commit that has undone a change does.
  - If each of two has such a commit that the other one lacks, the three-way rule decides, with
    what these two have in common. That can go back through earlier rounds of merges. If 100 pairs of
    versions are not enough to decide, the merge fails with `LimitExceededError`, which names the
    element, instead of guessing. One value for it on both sides is the way out.
  - Where that is a conflict, the element has no base, and it is a conflict again unless both
    sides have the same value. `base` is then a value that neither side has: the last one that
    they had in common, if there is one.
- Versions without a common ancestor, for example on both sides of a
  [cut](#endless-histories-without_history), have no base (`LineageError`).

### Nodes implied by their edges

So far a node is an element like any other: it is there until a change removes it, and that is a
conflict if the other side links to it. Not every graph has such nodes. The terms of [RDF](rdf.md) are
there as long as a triple has them. Nobody adds or removes a term, so there can be no conflict about
one. Everything that applies the three-way rule takes `implied_nodes=True` for such graphs:
`apply_diff`, `merge`, `merge_changes`, `rebase`, `amend`, `revert`, and `publish` and `transaction` of a
[repository](#repositories). **Always pass it for RDF.** (In Rust, the functions with `_with` at the end
take `Nodes::Implied`; in WebAssembly, the requests take the field `implied_nodes`.)

Edges, parallel edges, weights and attributes then follow the rules above, with the same conflicts,
and nodes follow from them:

- An edge that the change adds or keeps brings its ends, and an attribute that it sets brings its
  node.
- A node goes with the last edge or attribute that the change takes, whether the change removes the
  node or not. As long as it has any other, it stays, even if the change removes it.
- A node that stands alone, with neither edges nor attributes, is still an element of its own. One
  that was there before stays unless the change removes it, and one that the change adds is there
  afterwards. A change set need not name any other node.

So `missing_endpoint` and `node_in_use` do not occur, nor do `missing_attribute_target` and
`attributes_in_use` for a node. (They remain for an edge of a simple graph, whose attributes need it.)
What each side has done with edges and attributes decides, and two sides can take a node together,
without either of them having removed it:

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_nodes(["a", "b", "c"])
g.add_edges([("a", "b", 1), ("a", "c", 1)])
base = g.commit("base")
one, two = base.branch(), base.branch()
one.remove_node("b")          # b goes with its only edge
two.remove_edge("a", "c")     # a has one edge left on each side, another one
two.add_edge("b", "c", 1)
one, two = one.commit("one"), two.commit("two")
try:
    cg.merge(one, two)
except cg.MergeConflictError as error:
    assert [(c.kind, c.node) for c in error.conflicts] == [("missing_endpoint", "b")]
merged = cg.merge(one, two, implied_nodes=True)
assert merged.edges() == [("b", "c", 1)] and merged.nodes() == ["b", "c"]
```

In RDF, an annotation of a triple is an element, too. A version [keeps it](rdf.md#the-mapping) in the
edge of its triple if it is the only one there, and as triples of its own if there are several. It is the
same annotation in both places: it comes and goes by itself, and what is left is kept as loading it
would keep it ([merging versions](rdf.md#merging-versions) has the rule for conflicts). If there are
several versions to start from, the base of a triple's edge follows from what they say about the triple
together, and can be a value that none of them has. A graph without triple terms has no such elements, and
nothing else changes for it.

For versions in which no node stands alone, like those that `rdf.load_into` and `sparql.update` make,
this holds:

- No operation leaves a node alone, and no conflict is about a node.
- `merge(a, b)` and `merge(b, a)` have the same content or both raise.
- `apply_diff(diff(a, b))` on a branch of `a` gives the content of `b`, and `revert` of the newest
  commit gives that of its parent.
- `merge_changes(ours, theirs)` equals `diff(ours, merge(ours, theirs))`, and `apply_diff` of it on a
  branch of `ours` gives the merge or its conflicts, with the option in all three. What is in conflict
  does not count for the nodes that it lists, nor does an edge of a simple graph that is to go although
  one of its attributes is in conflict or was added meanwhile.

Nodes that stand alone can make a difference between the two orders of a merge. One that `ours` has
stays, and one that `theirs` has kept without its last edge goes with that edge.

`rebase`, `amend` and `publish` make merges again. A merge that comes out as it is only with implied
nodes is made again like that, also without the option: what was no conflict does not become one
afterwards. A repository does not need to know. When it loads a merge, it finds out what gives the same
content, and commit IDs do not depend on the option. (A merge for which a
[rule](#settling-conflicts) has kept every node that is in use has such a content, too, and is made again
like that.)

### Settling conflicts

Everything that applies the three-way rule takes `resolve=`, too. Without it, a conflict fails the call.
With it, conflicts are settled, and all the rest is merged as before:

- `"ours"`: what is there already wins. That is the version that a merge goes into, the workspace of
  `apply_diff`, the new base on which `rebase`, `amend` and `publish` replay commits, and for `revert` what
  has changed since.
- `"theirs"`: the change wins, that is the merged version, the change set, the replayed commit or the undoing.
- A function: it gets every `Conflict` and returns `"ours"`, `"theirs"`, `conflict.settle(value)` with
  another weight or attribute (`None`: without the edge or the attribute), or `None`, which leaves the
  conflict as it is. The call then fails with what is left. If the function raises, the call ends with its
  exception. In both cases nothing has changed, and a ref stays where it was.

(In Rust, the functions with `_with` at the end take `MergeOptions` with a `Resolution` or a function; in
[WebAssembly](wasm.md#operations), the requests take the field `resolve`: a side, or a list of the
conflicts that the error had, each with its decision.)

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_node("depot")
g.add_node("shop", {"price": 10})
g.add_edge("depot", "shop", 5)
base = g.commit("base")
left, right, closed = base.branch(), base.branch(), base.branch()
left.set_weight("depot", "shop", 7)
left.update_node_attrs("shop", {"price": 12, "phone": "555"})
right.set_weight("depot", "shop", 4)
right.set_node_attr("shop", "price", 9)
closed.remove_node("shop")
left, right, closed = left.commit("left"), right.commit("right"), closed.commit("closed")

ours = cg.merge(left, right, resolve="ours")
assert ours.weight("depot", "shop") == 7
assert ours.node_attrs("shop") == {"price": 12, "phone": "555"}

def rule(conflict):
    if conflict.kind == "edge":
        return conflict.settle(max(conflict.ours, conflict.theirs))      # the longer estimate
    return "theirs" if conflict.key == "price" else None                 # and nothing else

merged = cg.merge(left, right, resolve=rule)
assert merged.weight("depot", "shop") == 7 and merged.node_attr("shop", "price") == 9
assert cg.merge(right, merged).content_digest() == merged.content_digest()   # decided once

assert cg.merge(left, closed, resolve="ours").content_digest() == left.content_digest()
assert cg.merge(left, closed, resolve="theirs").nodes() == ["depot"]
```

A weight, an attribute or a parallel edge that both sides have changed gets the value of the winner. Each
attribute is a conflict of its own, so the winner's other changes and the loser's both stay. A conflict can
also be about whether something is there, because one side has removed what the other one has changed or
linked to. Nothing tells whether an edge went for its own sake or with its node, so the **removal as a
whole** wins or loses:

- If it wins, everything that the other side has made of the element goes, too: the attributes, and the
  edges at a node.
- If it loses, the element is there as the other side has it: with its attributes, and a node with those of
  its edges whose other end is there. (A change set for `apply_diff` knows only its own changes: it brings
  back what these say, and an edge whose weight it does not name stays a conflict.)
- An element with several conflicts is there as soon as one of them is decided like that. The others then
  count for the attribute or the edges that they are about.
- For RDF, with `implied_nodes=True`, the winner has said everything about the triple: whether it is
  asserted, and all of its annotations. (A change set says that only of the annotations that it names.)

So `merge(a, b, resolve="ours")` has the content of `merge(b, a, resolve="theirs")`.

The merge that comes out is a commit like any other, and what it has decided stays decided. The next merge of
the two branches begins after it, and loading it asks nothing. When `rebase`, `amend` or `publish` make it
again, a decision holds wherever both sides have what they had: the version on which the merge is made now,
and the merged version with what the new base has made of it since. So nobody is asked twice, also where the
commits before the merge meet what it has merged, and what the new base has taken back does not return. (In
RDF, that goes for each annotation of a triple, unless the merge has had a conflict about the triple: then it
goes for the triple as a whole.)

```python
later = right.branch()
later.add_node("kiosk")
later = later.commit("a kiosk")
both = cg.merge(left, later, resolve="ours")                   # 7 or 4? It stays 7
undone = cg.revert(later, later.version_id)                    # no kiosk after all

moved = cg.rebase(both, undone)                                # asks nothing
assert moved.weight("depot", "shop") == 7 and not moved.has_node("kiosk")
```

A value that neither side had is a change of the merge itself, and it is made again like the change of a
commit. Everything else is a new conflict, for `resolve` or for the caller. The answer counts more than an
older decision about the same thing, and it is about what the conflict names and nothing else.

## Traversals, shortest paths and structure

Determinism policy shared by every algorithm:

1. Neighbors are visited in ID order (UTF-8 bytes).
2. Priority-queue ties on equal distance are broken by ID.
3. A distance label changes only on strict improvement.

Consequently static results (BFS/DFS orders, distances, witness paths, components, topological
orders and spanning forests) do not depend on the order in which nodes and edges were inserted.

- `bfs(snapshot, source)`: reachable IDs in visit order, source first; nodes are marked when
  enqueued.
- `dfs(snapshot, source)`: preorder identical to a recursive DFS visiting neighbors in ID order,
  implemented with an explicit stack (no recursion, safe on very long chains).
- `shortest_path(snapshot, source, target)`: one minimum-cost path as a list, `[source]` if
  `source == target`, `None` if `target` exists but is unreachable; `NodeNotFoundError` for
  unknown IDs.
- `strongly_connected_components(snapshot)`: lists of IDs, each sorted, ordered by their smallest
  ID; on undirected graphs these are the connected components.
- `topological_sort(snapshot)`: the **lexicographically smallest** topological order (among the
  nodes currently without unprocessed predecessors, the smallest ID always comes first).
  `NotAcyclicError` (with `.cycle`, a list `[a, …, a]` whose consecutive pairs are edges; a
  self-loop is `[a, a]`) if a directed cycle exists; `GraphKindError` for undirected graphs.
- `minimum_spanning_forest(snapshot)`: `(u, v, weight)` with `u <= v`, sorted by `(u, v)`. Edges of
  equal weight are taken in `(u, v)` order, which makes the forest unique; self-loops never belong
  to it. `GraphKindError` for directed graphs. The [`SpanningForest`](#analytics-indexes) index
  keeps the same forest current across versions.
- `bridges(snapshot)`: edges whose removal increases the number of connected components, as
  `(u, v)` with `u <= v`, sorted; `articulation_points(snapshot)`: nodes whose removal does, sorted.
  Self-loops are never bridges. Undirected graphs only (`GraphKindError`).
- `dominator_tree(snapshot, root)`: `{node: immediate dominator}` for every node reachable from
  `root` except `root` itself, in ID order. `d` dominates `v` when every path from `root` to `v`
  passes through `d`; the immediate dominator is the closest strict one, so the pairs form the
  unique dominator tree. Arcs are followed in their direction (both ways on undirected graphs).
  The index `dominators(snapshot, root)` keeps it current across versions
  ([analytics indexes](#analytics-indexes)).
- `pagerank(snapshot, *, damping=0.85, max_iterations=100, tolerance=1e-10)` and
  `label_propagation(snapshot, *, max_iterations=10)` follow the LDBC Graphalytics definitions
  (PageRank with dangling mass spread uniformly; CDLP with synchronous updates, the most frequent
  neighbor label winning and ties going to the smallest label). Weights are ignored; on directed
  graphs CDLP counts both in- and out-neighbors. Nodes are processed in ID order and sums run in a
  fixed order, so the results depend only on the content and are bit-identical across lineages,
  runs and platforms with IEEE-754 doubles. `tolerance` bounds the L1 change of an iteration;
  `converged` reports whether the last iteration stayed within it (for CDLP: changed no label).

### Shortest-path indexes

`sssp(snapshot, source, *, policy="conservative", direction="forward")` returns an immutable
`Paths` index (mode `"build"`). With `direction="reverse"` it indexes distances **to** `source`
along arc direction (a single-target index; identical to forward on undirected graphs).

- `distance_to(node)`: exact `int` or `None`; `path_to(node)`: one witness or `None`, in travel
  order (`[source, …, node]`, reversed: `[node, …, source]`).
- `distances()`: `{node: distance}` for every reachable node (root included), in ID order;
  `reachable_count`: its size.
- `tree()`: `{node: predecessor}` for every reachable node except the root (reversed: the next hop
  towards the root), in ID order.
- `source`, `direction`, `policy`, `version_id`, `snapshot`, `mode`, `stats`, `at(target)`,
  `diff(other)`, `with_policy(policy)` (the same index with another policy for future `at`
  calls; `O(1)`). Unknown nodes raise `NodeNotFoundError`.
- Witnesses are simple paths whose edges exist with exactly the reported total cost. Predecessor
  chains never contain cycles, even with zero-weight cycles in the graph.

### Advancing an index: `at(target)` and update policies

`target` must be the same version or a descendant in the same lineage; a version that
[`without_history`](#endless-histories-without_history) made from the index's version, and the
descendants of that one, count as descendants.

| Target | Result |
|---|---|
| same version | the same index, mode unchanged |
| descendant, only insertions, new nodes and kept or lowered weights on the way | `mode == "incremental"` (both policies) |
| descendant with removals or weight increases on the way, `policy="conservative"` | `mode == "rebuild"`; `stats["reason"]` names the first such change |
| the same, `policy="dynamic"` | `mode == "incremental"`, unless the labels that depend on removed or more expensive arcs exceed half of the reachable labels: then `"rebuild"` with that reason |
| ancestor, sibling, other lineage | `LineageError`; the index is unchanged |
| descendant without the root node | `SourceMissingError` |

- **Conservative** (the default, and the 0.1 contract) checks every commit on the path: a weight
  raised in one commit and lowered back in the next still forces a rebuild. Net-zero edits inside
  one commit disappear and do not.
- **Dynamic** works on the **net** change between the two versions: it invalidates the labels
  whose shortest-path-tree path uses a removed or more expensive arc, restarts them from their
  incoming arcs and settles them together with any improvements (see
  [algorithms](algorithms.md#dynamic-repair)).
- Indexes derived with `at` inherit their policy and direction. Repeated `at` calls from the same
  index are independent.
- Distances are always identical to a fresh build. An incremental result may keep a different
  equal-cost witness than a fresh build; the same schedule always yields the same witnesses,
  whatever IDs other branches of the lineage interned (improvement seeds are tried in ID order).

`Paths.diff(other)` lists the distances that differ between two versions
([differences](#differences-between-two-versions-of-an-index)).

### Connectivity indexes

`connectivity(snapshot, *, policy="conservative", weak=False)` returns an immutable `Components`
index. Undirected graphs only, unless `weak=True` (weakly connected components of a directed
graph: orientation ignored); a directed graph without `weak=True` raises `GraphKindError` instead
of guessing between weak and strong connectivity.

- `connected(u, v)` (a node is connected to itself), `component_size(u)`, `representative(u)` (the
  smallest ID in the node's component, which names it), `components()` (each sorted, ordered by
  smallest ID), `component_count` (isolated nodes count), `weak`, `policy`, `mode`, `stats`,
  `version_id`, `snapshot`, `with_policy`, `diff`, and `at(target)` with the same target rules as
  `Paths.at`. Weights never matter.
- Conservative: any node or edge removal on the way rebuilds with a reason.
- Dynamic: a removed edge keeps the update incremental if its endpoints are still connected in the
  target (verified by a bounded search from both endpoints). The search expands one node on the
  side that would have read fewer entries after expanding its next node, breaking ties in favor
  of the smaller endpoint ID. A node removal stays incremental if the node was isolated in
  the previous version (no edge to another node; a self-loop does not count).
  A removal that disconnects a component, a removed node with an edge to another node,
  or searches that exceed their [work budget](#work-budgets) rebuild with a reason.

### Analytics indexes

`strong_components(snapshot, *, policy="conservative")`, `triangles(…)`, `core_numbers(…)`,
`max_flow(snapshot, source, sink, *, policy=…)` and `dominators(snapshot, root, *, policy=…)`
return immutable indexes with the same members and `at(target)` rules as `Components` (`mode`,
`policy`, `stats`, `version_id`, `snapshot`, `with_policy`, `diff`). Every answer they give is unique (a
partition, counts, core numbers, a flow value and the minimal minimum cut, a dominator tree), so an
incremental result always equals a fresh build on the target.
Their internal certificates (topological labels, the k-order) may differ from a fresh build's and
are not exposed. The flow itself may differ, too, and only `MaxFlow.flow()` shows it.

- **`StrongComponents`** (directed graphs; `GraphKindError` otherwise): `strongly_connected(u, v)`
  (every node is strongly connected to itself), `component_size(u)`, `representative(u)` (the
  smallest ID in the node's component), `components()` (each sorted, ordered by smallest ID),
  `component_count`, `is_acyclic()` (every component is a single node and no node has a self-loop)
  and `reaches(u, v)` (an exact directed reachability test; every node reaches itself). Arc
  insertions are incremental under both policies. An arc against the
  topological order out of a component that no arc enters (a source, such as a new node), or into
  one that no arc leaves (a sink), moves that component next to the other end without a search;
  otherwise ordered searches cross a multi-node component through its *boundary lists* (its
  members with arcs to or from other components) instead of walking it. Conservative: any removal
  rebuilds with a reason. Dynamic: removing an arc between components changes nothing. A
  multi-node component built or recomputed by the index carries a *certificate*: an out-tree and
  an in-tree of its arcs rooted at one member. Removing an arc inside it that is in neither tree
  changes nothing; a removed tree arc is replaced by another arc of the component into (or out
  of) the same node from a node closer to the root, a local repair (`stats["tree_repairs"]`).
  Only when it finds no such arc (at a hub it does not read the whole list), and in components
  without a certificate (those merged by insertions, or whose certificate needed this fallback
  before), a bounded bidirectional search looks for a bypass, always on the side that has read
  less, and the component is recomputed locally if none exists. The index rebuilds
  with a reason when the ordered searches of inserted arcs or the repairs and bypass searches of
  one update exceed their [work budget](#work-budgets), when the recomputed components hold more
  than half of the target version's nodes, or when a component's label interval is exhausted.
  Inserted arcs whose label interval spans at least a quarter of the topological order are
  processed first, each with a smaller budget, so that an update whose cycles run through much of
  the graph rebuilds after little work.
- **`Triangles`** (undirected graphs): `triangle_count`, `triangles(node)`, `node_triangles()`,
  `clustering(node)` = `2t / (d (d - 1))` with `d` the number of neighbors other than the node
  itself (`0.0` when `d < 2`), `average_clustering()` (mean over all nodes, `0.0` without nodes)
  and `transitivity()` (three times the triangles divided by the connected triples, `0.0` without
  triples). Self-loops and weights do not affect these results. A loop counts once in the degree
  used to orient edges during a build, so it can change the work. Insertions are incremental
  under both policies and removals under `"dynamic"`; an update whose adjacency scans exceed its
  [work budget](#work-budgets) rebuilds with a reason.
- **`CoreNumbers`** (undirected graphs): the core number of a node is the largest `k` such that it
  belongs to a subgraph in which every node has at least `k` neighbors (self-loops and weights
  ignored; isolated nodes have `0`). `core_number(node)`, `degeneracy` (largest core number, `0`
  without edges), `k_core(k)` (sorted IDs with core number at least `k`), `k_core_size(k)` and
  `core_numbers()`. Insertions are incremental under both policies and removals under
  `"dynamic"`; an update whose work (adjacency entries scanned plus k-order positions reassigned)
  exceeds its [work budget](#work-budgets) rebuilds with a reason.
- **`MaxFlow`** (both graph kinds): weights are capacities; an undirected edge carries up to its
  capacity in either direction; self-loops carry nothing. `value` (an `int`), `source_side()` (the
  source side of the **minimal** minimum cut: the nodes reachable from the source in the residual
  graph of any maximum flow, sorted), `on_source_side(node)`, `cut_edges()` (`(source-side
  endpoint, sink-side endpoint, capacity)` for the edges leaving the source side; the capacities
  add up to `value`), `source`, `sink`. `source == sink` raises `InvalidValueError`; `at` to a
  version without the source or the sink raises `SourceMissingError` / `SinkMissingError`.
  `flow()` lists the maximum flow that the index holds: `(tail, head, amount)` for every edge with
  a net flow, sorted by ID, with exact amounts. An undirected edge appears in the direction in which
  it is used, and of two opposite arcs at most one appears. The amounts keep the capacities, as
  much arrives as leaves at every node but the source and the sink, and `value` is what leaves the
  source less what arrives there. **A graph can have several maximum flows, and which one an index
  holds depends on its history**: after `at`, `flow()` may differ from that of a new index for the
  same version, and flow may go round in a circle. The value and the cut are always the same, and
  `diff` compares only the sides of the cut. The list is computed on every call, by reading the
  whole flow.
  Insertions and capacity increases are incremental under both policies (`stats["reused_cut"]` is
  `True` when a local search proved that the previous flow is still maximum). Conservative
  rebuilds on any removal or capacity decrease. Dynamic keeps the flow and the cut if these neither
  cut the flow nor close a residual arc within the source side, and otherwise repairs them by
  cutting the flow back and rerouting it. Repairs whose rerouting searches exceed their
  [work budget](#work-budgets) rebuild with a reason; the Dinic phases that follow are not
  budgeted, and a warm start can need more of them than a fresh solve on the same version. A flow
  of value 0 leaves nothing to continue from, so an update that would have to solve from one says
  so: it reports a rebuild with a reason if the previous flow was 0 and the search reaches the
  sink, exceeds its [work budget](#work-budgets) or the source side may have shrunk, and if
  removals or decreases cut the whole previous flow and the sink can still be reached.
- **`SpanningForest`** (`spanning_forest(snapshot, *, policy="conservative")`, undirected graphs;
  `GraphKindError` otherwise) holds the forest of `minimum_spanning_forest`, with the members and
  `at(target)` rules above. `edges()` is exactly `minimum_spanning_forest(snapshot)` (`(u, v,
  weight)` with `u <= v`, sorted by `(u, v)`; edges of equal weight ordered by their smaller, then
  larger endpoint ID, so the forest is unique), `edge_count` (the node count minus the number of
  connected components), `total_weight` (an exact `int`, possibly above `2**64 - 1`) and
  `in_forest(u, v)` (`False` for `u == v`). Multigraphs use their projection, as the static
  function does. Under both policies an inserted edge, or a non-forest edge that gets cheaper,
  replaces the heaviest edge of the forest path between its endpoints if it is lighter (the
  cycle rule; it joins two trees if no path exists), and a forest edge that gets cheaper keeps
  its place. Conservative rebuilds on any node or edge removal or weight increase. Dynamic
  ignores non-forest edges that get more expensive or disappear, and cuts a forest edge that
  disappears or gets more expensive, reconnecting the two trees with the lightest edge between
  them, found by reading the adjacency of the tree that runs out of entries first while both are
  read in turn. The cost follows the forest paths and cut sides an update visits — no
  polylogarithmic bound: on a path-shaped forest one insertion can walk most of the graph — and
  an update whose work exceeds its [work budget](#work-budgets) rebuilds with a reason.
- **`Dominators`** (both graph kinds; arcs are followed in their direction, both ways on an
  undirected graph): `dominates(a, b)`, `idom(node)` (`None` for the root and for unreachable
  nodes), `is_reachable(node)`, `reachable_count` (the root included), `tree()` (the result of
  `dominator_tree` on the version: `{node: immediate dominator}` for every reachable node except
  the root, in ID order) and `root`. `a` dominates `b` when both are reachable from the root and
  every path from the root to `b` passes through `a`; a reachable node dominates itself, an
  unreachable node dominates nothing and is dominated by nothing (`dominates` returns `False`).
  `dominates` takes `O(log d)` steps for `b` at depth `d` in the tree. An unknown root raises
  `NodeNotFoundError`; `at` to a version without the root raises `SourceMissingError`. Weights
  are ignored. Insertions are incremental under both policies: an arc between reachable nodes
  moves exactly the nodes whose immediate dominator changes and rewrites the depths of their
  subtrees (it costs those subtrees and their outgoing arcs); an arc from a reachable into an
  unreachable part computes the new part's tree, hangs it under the arc's tail and inserts the
  new part's arcs into the old part like the first case (it costs the new part, its arcs and those
  insertions). Conservative rebuilds on any removal with a reason. Dynamic handles removals
  before insertions: it recomputes the subtree of each hit node's immediate dominator (a node is
  hit by its own removal and by a removed arc into it from a reachable node, unless that arc
  entered a dominator of its tail); arcs leaving nodes that became unreachable count as removed
  too, so the subtrees grow until no such arc leaves them, and it rebuilds with a reason when
  they hold more than half of the previous version's reachable nodes. Either way an update whose
  work exceeds its [work budget](#work-budgets) rebuilds with a reason. Deep trees favour the
  index: one insertion or removal touches one subtree, while on a shallow tree (most nodes
  hanging under the root, as in random graphs) insertions rarely change anything and removals
  rebuild.
- **`Datalog`** (`datalog(snapshot, program, *, policy="conservative", max_facts=…, max_work=…)`,
  both graph kinds; see [Datalog](datalog.md)) materializes the relations a program of rules
  with recursion, stratified negation and aggregates derives from the snapshot, with
  `relation(name)` (sorted facts), `contains`, `count`, `relations()`, `fact_count`,
  `explain(name, fact)` (a well-founded derivation down to snapshot facts) and `changes(other)`
  ([below](#differences-between-two-versions-of-an-index)), and the members and
  `at(target)` rules above. Every relation equals a fresh evaluation on the version. Counting
  maintains non-recursive relations, deletion in rank order with rederivation (DRed) the
  recursive ones, and aggregates recompute the groups whose matches changed. Conservative is
  incremental only for programs without negation and aggregates, along commits that delete no
  fact the program reads, and rebuilds with a reason otherwise; dynamic maintains every change.
  Either way an update rebuilds with a reason when what the version loses is [expected to cost
  more](datalog.md#when-an-update-gives-up) than a full evaluation, or its work exceeds `max_work`.
- **`StandingQuery`** (`standing_query(snapshot, text, params=None, *, policy="conservative", max_rows=None)`,
  both graph kinds; see [standing queries](standing-queries.md)) holds the result of a
  [query](query.md): `result` (equal to `query` on the version, row for row and in order),
  `changes(other)` (the rows added and removed between two versions of the query, a multiset
  difference) and `timeline(versions)`, with the members and `at(target)` rules above. Delta
  queries seeded at the changed elements find the matches lost on the previous version and
  gained on the target, each once; `count` and integer `sum` are maintained through counts and
  the other aggregates recomputed for the groups whose matches changed. Conservative maintains
  insertions and rebuilds, with the first such change as the reason, on any removal or change of
  a weight or attribute the query reads; dynamic maintains every change. Pattern
  predicates, `EXISTS`, `COUNT { ... }` and pattern comprehensions are followed through the variables that they
  take from outside, also within each other. Queries with shortest paths, or with a subquery that has more than `MATCH`, `WHERE`,
  `RETURN` and `UNION` inside, are evaluated from scratch on every version that has
  changed in what they read (`maintained` is `False`,
  such an `at` a rebuild with the reason; otherwise the result is kept), and so are the versions on which a step has more complete
  rows than the [row limit](standing-queries.md#row-limits) (`max_rows`). An update raises an error exactly when `query` does on
  the target.
  An update whose work exceeds its [work budget](#work-budgets) rebuilds with a reason.
- **`sparql.StandingQuery`** (`sparql.standing_query`, directed multigraphs; see
  [standing SPARQL queries](sparql.md#standing-queries)) holds the result of a `SELECT` or
  `ASK`. It agrees with `sparql.query` on every version, including row order, ties, pages
  and errors. It maintains occurrences and joins in persistent trees, revisits changed groups
  and invalidates the reads of correlated `EXISTS` expressions. Conservative maintains insertions;
  dynamic also maintains removals. The same lineage and descendant rules apply. A move that
  exceeds its [budget](#work-budgets) rebuilds. A query without an incremental plan (for example
  a path with `+` or a call to `RAND`) is evaluated again, a rebuild with a reason, when something
  [that it reads](sparql.md#maintenance-and-rebuilds) has changed, and keeps its result otherwise.
- **`shacl.Validator`** (`shacl.validator(snapshot, shapes, *, policy="conservative", graph=None, max_solutions=None)`,
  directed multigraphs holding RDF; `GraphKindError` otherwise; see [SHACL](shacl.md)) holds the
  SHACL validation of the data graph (the default graph, a named graph or a union of
  graphs), or of everything that an `ontology.Reasoner` given as `data` entails, with `conforms`,
  `results` (sorted `ValidationResult` tuples, a multiset), `results_for(node)`,
  `focus_node_count`, `report()` and `changes(other)`
  ([below](#differences-between-two-versions-of-an-index)), and the members and `at(target)` rules
  above. `max_solutions` bounds each step of each SPARQL query, including on updates; exceeding it
  raises `LimitExceededError` naming the shape. Only the data moves: `GRAPH $shapesGraph` reads
  the original shapes graph. The results always equal a fresh validation of the version.
  With a limit, every focus node that can run a query is checked again, since intermediate
  solutions count even when they do not reach the result. Otherwise an update validates again the (shape, focus
  node) pairs whose targets or reads a changed triple touches, found by a backward search along
  the shapes' paths and the patterns of their [SPARQL queries](shacl.md#incremental-validation) over
  the target version. Conservative rebuilds with a reason when a commit removes a triple whose
  predicate the shapes read (any triple if a shape is closed or a query reads every predicate);
  dynamic maintains every change. Either way an update rebuilds with a reason when `rdfs:subClassOf`
  changes alter the subclasses of a class the shapes use or lead to an edge that is no triple, or when
  the search for those pairs
  exceeds its [work budget](#work-budgets). For a [reasoner's
  entailments](shacl.md#validating-what-an-ontology-entails) the results equal a validation of the
  materialized snapshot, an update starts from the entailed triples that changed, and the class
  hierarchy needs no rebuild; `at` takes a snapshot, or the reasoner of the target version. Shapes that
  require entailments (`sh:entailment`) are refused for a snapshot.

#### Work budgets

Bounded searches and scans count adjacency entries. An undirected edge has one per distinct
endpoint (one in total for a loop). A directed edge has one in the tail's outgoing list and
one in the head's incoming list, even for a loop.
The budgets are computed from the target version, `n` being its number of nodes and `m` its number
of edges. One update rebuilds with a reason as soon as its work would exceed:

| Index | Work | Budget |
|---|---|---|
| `Components` (dynamic) | entries examined by all reconnection searches | `max(1024, ⌊(n + m) / 4⌋)` |
| `StrongComponents` | entries examined by the ordered searches of inserted arcs (including the checks for a source or sink end); separately, by the certificate repairs and bypass searches of removed arcs | `max(1024, ⌊(n + m) / 4⌋)` each |
| `StrongComponents` (one inserted arc whose label interval spans at least a quarter of the labels in use) | entries examined by that arc's ordered searches (including the checks for a source or sink end) | `max(1024, ⌊(n + m) / 64⌋)`, within the budget above |
| `Triangles` | entries scanned (the shorter list of each changed edge) | `max(4096, 2 (n + 2m))` |
| `CoreNumbers` | entries scanned plus k-order positions reassigned | `max(4096, n + 2m)` |
| `MaxFlow` (dynamic repairs) | entries examined by the rerouting searches | `max(4096, 4 (n + 2m))` |
| `MaxFlow` (previous flow 0) | entries examined by the search from the new residual arcs leaving the old source side | `max(4096, ⌊s · m / (2n)⌋)`: from the average degree, an estimated eighth of a level search over the old source side (`s` nodes). It does not follow the actual size of the next search: see [maximum flow](algorithms.md#maximum-flow-and-minimum-cut-incremental) |
| `SpanningForest` | entries read by the cut rule plus parent links read by path searches and re-rootings and links that re-rootings reverse. Setting the link of one node to cut, hang up or reweight an edge is not counted: at most two such writes per changed edge | `max(4096, n + 2m)` |
| `Dominators` | entries examined (depth-based searches, searches for newly reachable nodes, subtree enumerations and local Lengauer–Tarjan runs) plus nodes written (a recomputed node whose entry stays the same is not) | `max(4096, ⌊(n + 2m) / 4⌋)` |
| `StandingQuery` | candidate nodes and edges examined by the delta queries in both versions (prefix searches and the query's own search), plus seeds | `max(4096, w)`, with `w` the work of the last full evaluation in the standing query's history |
| `sparql.StandingQuery` | scan entries, triple candidates, pair comparisons, operator visits and occurrences emitted ([details](sparql.md#what-an-update-does)) | `max(4096, w)`, with `w` the work of the last full evaluation |
| `shacl.Validator` | adjacency entries (or facts of a reasoner) examined by the search for the pairs to validate again, plus its steps; validating them has no budget, since a full validation validates them as well | `max(4096, ⌊w · f / (2 f₀)⌋)`: half of a full validation of the version that the update starts from, which has `f` (shape, focus node) pairs, with `w` the work of the last full validation (build or rebuild) in the validator's history and `f₀` its pairs, both with those pairs that updates added since, as long as the version has more of them than `f₀` |

Because of the floors, work below 1,024 (or 4,096) entries never exhausts a budget, however small
the graph: inserting every edge of a 10-node graph does not make `Triangles` or `CoreNumbers`
rebuild.

`Datalog` indexes, and with them the [reasoners](ontology.md), have no fixed budget but `max_work`.
An update compares what it expects its losses to cost with a full evaluation, while it goes on
([when an update gives up](datalog.md#when-an-update-gives-up)).

### Incremental PageRank and local measures

- `pagerank_index(s, *, damping=0.85, tolerance=1e-6)` holds the PageRank of `pagerank` (uniform
  teleport, dangling nodes spread evenly, weights ignored) with a guaranteed bound:
  `error_bound` bounds the L1 distance from the exact scores, never exceeds `tolerance` and
  covers the rounding errors of the computation, which grow like `1/(1 − damping)`. It keeps the
  estimate's residual and, on `at(target)`, changes the residual only at the out-neighbors of
  nodes whose arcs changed, folds the uniform effect of a changed node count or dangling mass in
  by an `O(1)` rescaling (derived from running sums of the scores and residuals, so it stays
  accurate when a change moves almost all the mass), and pushes residuals above
  `tolerance · (1 − damping) / (2n)` along out-arcs (signed forward push; Zhang, Lofgren and Goel,
  KDD 2016); a self-loop is pushed in closed form (the geometric series of its returns). Nodes
  are seeded and rechecked in ID order, so the scores, bound and stats depend only on the
  versions the index went through. If the bound would then exceed `tolerance`, a cleanup pass
  recomputes the residual from the scores and pushes every node (`stats["cleanup"]`). A change
  moves every score a little, so the work grows as the tolerance shrinks: on a random
  30,000-node graph at tolerance `1e-4`, adding one node with an arc took 2,711 pushes against
  344,264 for the build (measured with
  `cargo run --release -p chronograph-core --example pagerank_updates`). `damping` must lie in
  `[0, 1)` and `tolerance` be positive. The residual of a cycle shrinks only by a factor
  `damping` per round, so a damping factor very close to 1 cannot always be certified: an update
  stops when the rounding errors alone exceed half the tolerance even after cleanup, when the
  decay over the last pass predicts more than four times the remaining work, or after about a million
  rounds of pushes over the graph (`2²⁰`). `at(target)` then rebuilds (`mode == "rebuild"`), as
  it does when either version has no nodes, and `stats["reason"]` names the cause (`"the
  previous version has no nodes"`, `"the target version has no nodes"`, `"the update exceeded
  its limit of pushes"`, `"the residual decayed too slowly to converge within the limit of
  pushes"`, `"the rounding errors exceeded half the tolerance"` or `"the uniform part of the
  residual could not be folded in"`); `stats["pushes"]` then counts the abandoned attempt too.
  A build that stops this way raises `ConvergenceError` (`NoConvergence`) promptly instead of
  running for hours. Here `.iterations` counts pushes in the failed build, capped at `2³² − 1`.
- `local_index(s, function, *, radius=1)` stores `function(snapshot, node)` for every node. The
  function must depend only on the graph within `radius` hops of the node, ignoring direction
  (nodes, edges, weights and attributes there). `at(target)` calls it again only for the nodes
  within `radius` hops of a change (added or removed nodes, endpoints of added, removed or
  reweighted edges, nodes and edge endpoints whose attributes changed) in either version, in ID
  order, and shares every other value; so the values always equal a fresh `local_index` on the
  target. Values are attribute values, nested at most 32 levels, or `None`; the function's
  exceptions, and the one for any other value (`InvalidValueError` or `TypeError`; Rust
  `InvalidArgument`), propagate and leave the existing index unchanged.
- Both indexes move to any version of the lineage, not only descendants (`LineageError` for
  another lineage), and store their per-node values in persistent vectors shared between versions.

### Differences between two versions of an index

Two indexes of one kind can be compared: any two versions of one lineage, in either direction — an
ancestor and a descendant, siblings, one that followed the versions and one that was built anew.
`old.diff(new)` lists the nodes they answer differently for, as `{node: (old, new)}` in ID order:

| Index | What is compared |
|---|---|
| `Paths` | the distance (`None`: unreachable); another witness for the same distance is no change |
| `Components`, `StrongComponents` | `representative(node)`, so a component that takes in others, or splits, keeps its name for the nodes that stay with its smallest ID |
| `Triangles`, `CoreNumbers` | the node's triangle count, its core number |
| `Dominators` | `idom(node)` (`None`: unreachable); a node whose depth alone changed is not listed |
| `MaxFlow` | `on_source_side(node)`: the nodes that change sides of the minimal minimum cut |
| `SpanningForest` | the edges of the forest: `{(u, v): (old, new)}` with `u <= v` and the weight in each forest, `None` for an edge that is not in it |
| `LocalIndex` | the value; that both hold values of the same function is not checked |

The indexes that hold what a program, a query, shapes or an ontology say of a version list what
appeared and what disappeared. `old.changes(new)` returns the `version_id` of `new` with `added`,
which only `new` has, and `removed`, which only `old` has:

| Index | What is listed |
|---|---|
| `Datalog` | the facts, `{relation: facts}` with an entry for every relation that the program defines |
| `StandingQuery` | the rows, a multiset difference ([standing queries](standing-queries.md#change-feeds-and-timelines)) |
| `sparql.StandingQuery` | the solution pages as multisets of RDF node IDs; for `ASK`, one empty row for true and none for false ([standing SPARQL](sparql.md#standing-queries)) |
| `shacl.Validator` | the validation results, a multiset difference: violations that are new and violations that are resolved |
| `ontology.Reasoner` | the entailed `triples`, the `unsatisfiable_classes` and the `inconsistencies` |

For these five indexes `timeline(versions)` returns one `changes` feed per target, moving one
index with `at`. Each target must be the same version or a descendant of the preceding one,
starting with the index's version. A repeated version gives an empty difference. An error
identifies the failing target.

`datalog_history`, `ontology.history` and `shacl.history` use the [same spans as a query](standing-queries.md#what-a-query-has-returned-query_history):
from `since` (the root by default) through the snapshot along the parent line. A merge brings
in the changes of the other branch at the merge, not at the dates of the other branch's commits.
An error on a later version than the first one names it (`AtVersion` in Rust). Nobody keeps the index that
moves along, so the default policy of all of them is `"dynamic"`: the answer is the same.

- Nodes that only one of the two versions has are not listed by `diff`; `diff` of the snapshots names
  them. The forest's edges are listed with the nodes that came or went.
- Every list has a fixed order, that of the index's own members (rows are sorted by their values), so
  it does not depend on the versions between the two or on how the indexes were made.
- Indexes of unrelated lineages raise `LineageError`. Indexes that answer different questions raise
  `IndexMismatchError`: other roots, directions or sinks; other programs, queries or parameters; other
  shapes or data graphs; other profiles. Policies and limits may differ.
- The cost is that of the parts the two indexes do not share: the blocks and tree nodes that the
  updates between them rewrote, or everything if one of them was built anew. `Components` and
  `StrongComponents` also read the smaller one of the two components that a listed node was and is in,
  and standing queries in both languages read both results unless `at` made one of the two from the other.
- `PageRankIndex` has no `diff`. Its scores are approximations within `error_bound`, and an update
  moves nearly all of them, so a list of the scores that differ would not say what changed.

### Stats

`stats` returns a new dict on every access (mutating it does not affect the index). Counters
describe only the operation that produced that index version and are exact (asserted on small
graphs in the test suite); when an update falls back to a rebuild, they count the work of the
abandoned incremental attempt as well as the rebuild's. Entries that an attempt left unread because
they did not fit in its work budget are not counted.

How an index was made, the reason and the counters follow from the versions that it went through.
They do not depend on what other branches of the lineage did, dropped ones included: changes are
processed, and ties broken, in the order of the IDs, and budgets grow with the nodes and edges of
the version. A reason that names a change names the first one that the update could not follow. If
every commit is checked (conservative policy), that is a change of the earliest such commit, a
removed node before an edge, and then the smallest ID. The version IDs in a reason are those of the
lineage, which numbers its commits over all branches. Two other entries describe the storage, which
keeps nodes in the order in which the lineage first saw their IDs: `copied_blocks` and `densified`.

| Key | Meaning |
|---|---|
| `mode`, `reason` | How the index was produced; the rebuild reason or `None`. |
| `version_steps` | Commits between the previous index version and this one (0 for a build). |
| `changed_edges` | Distinct logical edges changed on those commits (any kind). |
| `scanned_edges` | Adjacency entries examined (relaxations, affected-region and re-seeding scans, reconnection searches, BFS of builds, and for max flow every entry its level searches and blocking-flow DFS test). |
| `successful_relaxations` | Label writes with a finite distance (SSSP). |
| `changed_labels` | Distinct nodes whose label was written or invalidated (SSSP). |
| `seed_checks` | Changed arcs examined as improvement seeds (SSSP). |
| `heap_pushes`, `heap_pops` | Priority-queue operations; pops include stale entries (SSSP). |
| `copied_blocks` | Persistent-trie nodes (labels, union-find entries, certificates and boundary lists, per-node counts, the k-order and its table of levels, flows, cut sets, forest links, dominator-tree entries) newly allocated by an incremental update: copies of shared nodes and new nodes, a grown root included. 0 for builds and rebuilds. Sparse SSSP counts even allocations later discarded when a block is pruned or shared again. Densified SSSP counts only allocations for the result, not working copies made before the switch to the dense array. |
| `invalidated_labels`, `densified` | SSSP, dynamic policy: labels invalidated by removed or more expensive arcs. SSSP, both policies: whether the update reached `max(256, bound / 16)` label writes (repeated writes of a label included; `bound` is the length of a dense array, a slot for every ID that the lineage knew when the version's history got its newest one) and finished on such an array in the loop of a fresh build. It is still an incremental update (it starts from the previous labels and settles only the labels that improve or were invalidated), and results are identical either way. |
| `added_nodes`, `removed_nodes`, `verified_removals`, `unions`, `find_steps` | Connectivity: singleton components added and removed, removed edges verified to keep their endpoints connected, successful unions, parent links followed. |
| `ordered_insertions`, `searched_insertions`, `merged_components`, `relabeled_components`, `recomputed_components` | Strong components: inserted arcs that respected the topological order, and those against it (reordered by searches, or by moving a source or sink end), components absorbed by cycles, components whose topological label moved (not those that only gave up a part of their label interval), components recomputed after removals (also `added_nodes`, `removed_nodes`, `verified_removals` — removed arcs shown to keep their component strongly connected, by its certificate or a bypass search —, `tree_repairs` — removed certificate-tree arcs replaced by another arc, one per tree —, `find_steps`). |
| `inserted_edges`, `removed_edges`, `changed_triangles`, `changed_nodes` | Triangles: edges processed, triangles created or destroyed, nodes whose count changed. |
| `candidates`, `promoted`, `demoted`, `relabeled_nodes` | Core numbers: nodes that became candidates for a higher core number, core numbers raised and lowered by one, k-order positions reassigned. |
| `phases`, `augmenting_paths`, `repaired_pairs`, `reused_cut` | Max flow: Dinic phases (including the one proving maximality), augmenting and rerouting paths, node pairs whose flow exceeded a reduced capacity, whether the previous cut was reused. |
| `tree_steps`, `inserted_edges`, `removed_edges`, `swapped_edges`, `reconnected_edges` | Spanning forest: parent links read by path searches and re-rootings plus links that re-rootings reversed (0 for builds; the link that hangs a tree below its new parent is not counted), edges offered by the cycle rule (inserted edges and cheaper non-forest edges), forest edges cut by the cut rule (dynamic), offered edges that replaced the heaviest edge of their path, cuts reconnected by a crossing edge. `scanned_edges` counts the entries the cut rule read (and every entry for builds). |
| `searched_insertions`, `affected_nodes`, `moved_nodes`, `reached_nodes`, `recomputed_regions`, `recomputed_nodes`, `lost_nodes` | Dominator trees: inserted arcs (or heads of arcs leaving newly reachable nodes) that needed a depth-based search, nodes whose immediate dominator those searches changed, nodes whose depth they changed (the subtrees of the affected nodes; both counted per search), nodes that became reachable, subtrees recomputed after removals and their nodes (each finished run counts, also when a larger subtree replaced it or the update then rebuilt), nodes that became unreachable (removed nodes not included). |
| `touched_nodes`, `pushes`, `cleanup` | PageRank index: distinct nodes whose arcs, existence or residual the change itself altered (not those the pushes reach), push operations (including those of an update abandoned for a rebuild), whether a cleanup recomputed the residual and pushed every node. |
| `changed_facts`, `inserted_facts`, `deleted_facts`, `overdeleted_facts`, `rederived_facts`, `derivations`, `iterations`, `work` | Datalog: snapshot facts changed by the commits, derived facts added and removed, recursive facts deleted and put back, rule instances enumerated, semi-naive rounds and work units (see [Datalog](datalog.md#incremental-maintenance)). |
| `changed_nodes`, `changed_edges`, `seeds`, `delta_rows`, `added_rows`, `removed_rows`, `affected_groups`, `work` | Standing queries: nodes and edges whose state, as far as the query reads it, changed; seeds of the delta queries; matches they lost and gained; rows of the change feed; groups evaluated again; work units. `copied_blocks` counts the nodes of the persistent result (rows, groups, members) an update copied or allocated (see [standing queries](standing-queries.md#stats)). |
| `changed_triples`, `scanned_triples`, `compared_rows`, `delta_rows`, `affected_groups`, `group_rows`, `replanned`, `added_rows`, `removed_rows`, `work`, `copied_blocks` | Standing SPARQL queries: changes in the selected triples, candidates read, pairs inspected, occurrences emitted, groups and members visited, pattern inputs reordered, page changes, work units and B+ tree nodes allocated or copied by maintenance ([details](sparql.md#what-an-update-does)). |
| `changed_triples`, `affected_focus_nodes`, `validated_focus_nodes`, `inserted_results`, `removed_results`, `search_steps`, `work` | SHACL: triples of the data graph changed by the commits (net), (shape, focus node) pairs found by the dependency search and those validated again, results gained and lost, search steps and work units (see [SHACL](shacl.md#incremental-validation)). |

## Persistence

- `snapshot.to_bytes()` returns the canonical encoding of the version's content (directedness,
  graph kind, commit message, timestamp, nodes, edges, weights and attributes): equal content
  gives equal bytes. The [format](format.md) is versioned, checksummed and documented; a simple
  graph without attributes or timestamp keeps the version-1 encoding of earlier releases, and
  everything else (attributes, a timestamp or a multigraph) uses version 2.
- `Snapshot.from_bytes(data)` (any bytes-like object) returns the root of a **new** lineage with
  that content and message; malformed, truncated or corrupted input raises `SnapshotFormatError`.
  Version IDs, history and indexes are not stored: build indexes again after loading.
- `save(snapshot, path)` writes atomically (temporary file in the same directory, flushed and
  synced, then renamed; on POSIX the directory is synced too), so readers never observe a partial
  file; anything but a snapshot is a `TypeError` and leaves the file alone. `load(path)` reads it
  back. Windows does not let a file be replaced while somebody reads it, or be read while it is
  replaced, so there the two wait for each other, for at most 10 seconds (`PermissionError` then).
  A right that is missing looks the same to them, so that error can take as long.
- Snapshots pickle through the same encoding (same content and message, new lineage).
  [Diffs](#changes-and-merges), [repository handles](#repositories) and results that are plain data,
  such as `QueryResult`, pickle too, and so do
  [exact optimization results](linear-programming.md#checking-an-answer-again). Everything else (a
  workspace, an index, SHACL shapes, a `LinearProgram`, a record such as `CommitInfo`) could not be loaded again, so `pickle.dumps`
  raises a `TypeError`, whatever the protocol. The values in a pickled diff, result or
  [exception](#errors) keep every bit, too. Lists and dicts that a result or an exception shares with other
  objects of the pickle are shared after loading as well. (In a plain `dict` or `list`, Python's protocol 0
  writes every NaN as `nan`, also in one that such a result inside it shares.)
- `copy.copy` and `copy.deepcopy` of snapshots, indexes, diffs, SHACL shapes, exact optimization
  results and the records `DatalogChanges`, `CommitInfo`, `GcReport`, `PackReport`, `VerifyReport` and
  `RepairReport` return the same object (they are immutable), also inside a container.

## Repositories

A `Repository` keeps whole version histories on disk, shared by threads, processes and machines.
(Files, Git and databases do that, too: [compared with them](alternatives.md#versions-that-several-programs-share).)

- `Snapshot.commit_id` is the content-addressed ID (SHA-256, 64 lowercase hex digits) of a
  version **and its whole history**: the root content and every commit's message, timestamp and
  changes, those of merged versions included. Equal histories have equal commit IDs in every process
  and on every platform; any difference anywhere in the history changes the ID. Version IDs stay
  process-local.
- **The history of a commit** is, wherever a repository speaks of one, the commit itself, the
  history of its parent and, for a merge, the history of the version that it merged (`theirs`).
  Whatever keeps or copies a commit therefore keeps and copies what was merged into it, and
  [`revert`](#corrections-rebase-amend-and-revert) can undo it everywhere. In memory nothing
  changes: `Snapshot.history`, `is_ancestor_of`, `as_of`, `ancestor`, `common_ancestor` and `diff`
  follow the parents, for a loaded version as for any other.
- `Repository.init(path)` creates a repository (or opens the one at `path`); `Repository(path)`
  opens an existing one (`RepositoryError`, an `OSError`, if `path` is not a repository). A
  relative `path` is resolved against the working directory when the handle is created:
  `repo.path` is absolute, and the handle, its pickles and its servers keep addressing that
  directory when the working directory changes. The
  [layout and object encoding](format.md#repositories) are documented.
- `store(snapshot)` writes the commits of the snapshot's history that the repository lacks, each
  after those it builds on, as an immutable object file named by its commit ID, and returns the
  commit ID. It goes back only to the first commit that is stored, because a stored commit has its whole
  history; if the disk has lost a file, [`repair`](#check-and-repair) puts it back, and `store` does not.
  `load(commit_id)` reads a version back, checking every object it reads against its ID
  and every rebuilt commit against its object (`SnapshotFormatError` for corrupted data,
  `CommitNotFoundError` for a missing commit). It reads only what the handle does not remember (see
  below): a version stored or loaded through the handle is returned from memory, and a history is
  read back only to the newest remembered version, so `store(s)` followed by `load(s.commit_id)` on
  one handle is no read-back check; load through a fresh handle (or after `forget()`) to check what
  is on disk. `commit_id in repo` (Rust: `contains`) always looks at the disk, never at what the
  handle remembers, and forgets nothing; [below](#garbage-collection) is how long its answer holds.
  It looks for the object without reading it. If a pack cannot be read, because of a missing right or a format to
  come, and the commit is nowhere else, there is no answer but a `RepositoryError` (Rust: `try_contains`, while
  `contains` is `false` then). `log(commit_id)` reads and checks every object of a history and lists each commit
  once, oldest first: for a merge the history of its parent, then what the merge brought in, then
  the merge, whose `CommitInfo.merged` names the version merged.
  `log(commit_id, limit=n)` (Rust: `log_limited`) reads and checks at most `n` commits, newest
  first: start at `commit_id` and follow links breadth first, parent before the version merged,
  listing each commit once. This is the order of a history page, not timestamp order or, for
  merges, necessarily the reverse of the full log. Zero reads nothing; `None` means no limit.
  `after=commit` (Rust: `log_page`) continues in page order after that ID, even without a limit.
  It follows the headers through that commit to recover the pending links on both sides of
  merges, without checking the skipped objects again. Even for a zero limit, an ID outside
  the history raises `InvalidValueError`.
  `is_ancestor(a, b)` tells whether
  the history of `b` holds `a`, by reading only the headers of the objects in between, without
  checking their hashes; headers that lead round in circles, which only corruption can make them do,
  raise `SnapshotFormatError` here, in replication and from a server. Objects are never modified,
  only [garbage collection](#garbage-collection) deletes them, and only [`repair`](#check-and-repair)
  replaces one that is damaged.
- A handle remembers the versions it stored or loaded and keeps **one lineage per history**: loading
  a version that shares a stored commit with a remembered one continues the remembered lineage
  (newer commits are rebuilt on it), so versions loaded through one handle can be diffed, merged and
  rebased with each other and with the snapshots of that lineage stored through it. A snapshot of a
  lineage built independently with equal commits (two `Graph().commit("root")` calls give equal
  commit IDs) is stored as given, but loading its commits returns versions of the remembered
  lineage. The same goes for a history that holds two versions of one commit (the same change made
  twice on one version, both of them continued and then merged): a handle has one version of every
  commit, so it returns another version than the one stored, with the same commit ID and in the same
  lineage. `publish` and `update` compare commits, so they take either; `merge`, `rebase` and `diff`
  compare versions, so load what they combine through one handle. Loads that run at the same time
  through one handle return the same lineage. Other handles and processes build their own lineages.
  `forget()` drops the memory: what is loaded afterwards need not belong together with what was
  loaded before, or with what a load returns that was running meanwhile.
- **Refs** are named pointers to commits: `/`-separated parts of ASCII letters, digits, `-`, `_` and
  `.`, not starting or ending with `.`, not ending with `.lock`, not a Windows device name, at most
  200 bytes. A ref and a ref nested below it (`a` and `a/b`) cannot coexist (creating one while the
  other exists raises `RepositoryError`, also by a `push` to a server); deleting the last ref nested
  below a name removes its directories, so the name can become a ref again. Names are compared
  **exactly** on every file system: `MAIN` is not `main`. Windows and macOS keep both in one file,
  however, so a ref cannot be created beside a ref, or a directory of nested refs, whose name
  differs from its own only in letter case (`InvalidValueError` naming the other one). The rule is
  the same everywhere, so every repository can be copied to every platform. Refs that already differ
  only in case, which earlier versions could create on Linux, can still be read, moved and deleted
  there.
- `update_ref(name, commit_id, *, expected)` is a **compare-and-swap**: under the ref's lock file
  (`<name>.lock`, created exclusively) it checks that the ref holds `expected` (`None`: no ref) and
  replaces it atomically (`commit_id=None` deletes the ref); otherwise it raises `RefConflictError`
  (`.expected`, `.actual`) and changes nothing. Deleting a ref that does not exist
  (`commit_id=None`, `expected=None`) is a no-op, also when the name is a prefix of nested refs,
  which stay. Waiting longer than `lock_timeout` seconds (default 10, `0 <= lock_timeout < 2**64`) for another writer raises
  `RepositoryLockedError` (also a `TimeoutError`). Creating a ref also waits for the locks of refs that cannot exist beside it:
  those above and below it (`a` and `a/b`), and those whose names differ only in letter case. So of
  several writers that start together one creates its ref, and the others are told why they cannot.
  The error names the lock file, for a server too. Reading refs and objects takes no lock. Windows lets
  nobody open what another writer is deleting at that moment, though, so readers and writers wait until
  it is gone, for at most 10 seconds (`RepositoryError` then). Who has no right to create the lock file
  gets a `RepositoryError` soon, and not after `lock_timeout`: nobody holds that lock.
- **Locks of processes that have crashed.** A lock is taken over only if it is certain that its holder
  runs no more. On Windows the system deletes the lock file when its process ends, whatever ends it. On
  Linux the next writer removes it if it was made on the same machine, since its last start and in the
  same container (PID and time namespace), and no process with that number and start time is left.
  Everything else stays locked until somebody deletes the file by hand: a lock from another machine,
  from before a restart or a power failure, from another container or from an earlier version, every
  lock on macOS, and one on a system whose `/proc` hides the processes of others (`hidepid`). On Linux
  without hard links, a process killed just as it creates the lock can also leave an empty lock. Make sure
  that nobody is at work before you delete one.
- **Locks that get lost.** Somebody may delete the lock file of a writer that is at work, and a file
  server closes the files of a client whose connection breaks, which deletes the lock on Windows. So a
  writer asks directly before it replaces or deletes the ref whether it still holds its lock, and a
  collection before it moves or deletes objects. If not, that is a `RepositoryError` ("the lock was
  lost"), and the ref is where it was. Between that question and the change there is still a moment, far
  shorter than the work before it, in which a loss goes unnoticed.
- **A repository that has gone.** If its directory was moved or deleted, or its volume is no longer
  mounted, every operation of a handle that reads or writes files raises `RepositoryError`, and none
  begins a new history in what is there instead. When the directory is back, the handle works
  again. Only `init` (and a clone) creates `refs` and `objects`; a writer that misses one of them raises
  `RepositoryError`, too. Some tools do not copy empty directories: `init` on such a copy adds what is missing.
- **Files of other programs.** Files named `desktop.ini`, `thumbs.db` or `ehthumbs.db` in `refs`, in any
  case, are left there by programs that show directories. They are no refs, unless they hold a commit ID.
  Any other file there with a name that a ref can have, but no commit ID in it, is a damaged ref: `refs`,
  `gc` and clones raise an error that names the file.
- `publish(name, snapshot, *, base, implied_nodes=False, resolve=None, check=None, times="keep")` stores
  the snapshot and moves the ref from `base` (the commit the snapshot was built from) to it. If another writer
  moved the ref first, the
  writer's own commits are replayed on the new tip (by the three-way rule of `rebase`) and the update
  is retried: disjoint changes combine, identical changes agree, conflicting changes raise
  `ReplayConflictError`, and no update is lost. [`resolve`](#settling-conflicts) settles them instead:
  `"ours"` for the first writer, `"theirs"` for the last one, or a function. If yet another writer moves the
  ref while the commits are replayed, that starts again on the newest tip, and the function is asked again,
  also about conflicts that it has seen. For RDF, pass `implied_nodes=True`
  ([why](#nodes-implied-by-their-edges)): then two writers conflict only where they have changed the
  same triple in different ways. Its own commits are those after `base`, from parent to parent, that the
  tip's history does not hold; for a snapshot that does not descend from `base` (a merge into the
  remote tip, say), those after the newest one that the tip's history holds. A merge among them is
  made again with the same merged version, and a snapshot that has merged the tip is published as it
  is. Commits are compared by **commit ID**: nothing that `base` or the tip holds is ever replayed, so
  what other writers took back stays taken back, whichever version of the base the snapshot was built
  from. A tip that shares no commit with the snapshot raises `LineageError`, whether or not somebody has
  moved the ref: what was published gives way to another history only with `update_ref`. If the ref was
  **deleted**, there is no tip to replay on: `publish` raises `RefConflictError` with the `base` given
  as `.expected` and `.actual` `None`, and the ref stays deleted until someone publishes with
  `base=None`.
- **Times of several writers.** Whoever records when a commit was made (`timestamp=now`) and is not alone
  finds, sooner or later, that a writer who has begun later was faster. After the replay the commit would be
  earlier than its new parent, and times [never go back](#timestamps-and-time-travel). By default
  (`times="keep"`) that raises `TimeOrderError`, whose `.version_id` names the commit, and the ref stays.
  With `times="move"`, in `publish`, `transaction` and `rebase`, such a commit gets the time of its
  new parent, and one that is late enough keeps its own. A commit without a timestamp stays without one.
  A time then means **not before this moment**: the ref has named the commit at that time at the
  earliest, and it may have been made earlier. `as_of` and `Timeline` read these times as all others. What the
  graph holds does not depend on `times`. In `transaction`, `"move"` holds for `timestamp` as well, if the tip
  has a later time already when the block begins (a clock that is behind). Commits that the block makes itself,
  and those of `update`, are made with `commit`, which moves nothing.
- **Checks.** Two changes can each be right and wrong together: a link that closes a cycle, the second of two
  values that must be one. `check=` of `publish` and `transaction` takes a function that gets the version
  which is about to become the tip. If it raises, or returns `False` (`InvalidValueError`), nothing is
  published and the ref stays where it is. After a replay on the tip of another writer the check runs again,
  on what came out. So if every writer passes the check, the ref has never named a version that fails it.
  (What clients push to a server is checked only if [the server has a check](#a-server-that-checks-what-is-pushed).)
  An index of the last version that was
  let through moves to the next one, so a check costs what the change costs, and not the size of the graph
  ([recipe](recipes.md#guard-a-shared-branch-with-a-check), [with SHACL](shacl.md#a-gate-for-a-shared-graph)).
- `update(name, edit)` is a **serializable** read-modify-write: `edit(tip)` returns the next version
  built from the tip, by commits on it or by merging it (`None` if the ref does not exist; returning
  the tip itself writes nothing), and if the ref moved meanwhile `edit` runs again on the new tip.
  Every update sees all earlier ones, so counters and checks across the whole graph are safe; with
  `publish`, two concurrent increments of the same value would agree and collapse into one.
- `transaction(name, *, message="", timestamp=None, directed=None, multigraph=None,
  implied_nodes=False, resolve=None, check=None, times="keep")` is a context manager around `publish`: the
  block edits a workspace branched
  from the tip, which is committed and published on a normal exit. If the ref does not exist, that is a
  new graph, directed unless `directed=False` and a multigraph if `multigraph=True`; otherwise the two
  must match the tip when they are given (`InvalidValueError`). Nothing is written if the block raises, or
  if it neither edits nor commits: then `snapshot` is the tip as it was. An edit counts although it changes
  nothing, such as setting an attribute to the value that it has, and so does a commit without an edit: the
  ref gets another commit with the same content. For a ref that does not exist, a block that neither edits
  nor commits creates nothing (no ref, no object, and `snapshot` stays `None`), while a block that commits
  explicitly, even an empty graph, creates the ref.
- `publish` and `update` retry up to 1000 times when they keep losing races, then raise the last
  `RefConflictError`. Every ref update is atomic and linearizable; any number of threads, handles
  and processes may use one repository at once.
- **Replication** between repositories: `push(remote, name)` copies the objects the remote lacks
  and fast-forwards the remote ref; `fetch(remote, name)` copies without moving local refs and
  returns the remote commit ID; `pull(remote, name)` fetches and fast-forwards the local ref;
  `clone_to(path)` copies every ref, and `Repository.clone_from(remote, path, *, lock_timeout=10)`
  creates a repository from every ref of `remote` (the returned handle's lock timeout, the one
  given or the source handle's for `clone_to`, already applies to the ref updates of the copy).
  `clone_from` lists the remote refs before creating the destination. If a later transfer fails,
  the destination may remain. The remote is another `Repository` (a directory on a local, shared or network file system) or
  a `RemoteRepository` reached over HTTP (see [below](#replication-over-http)). Every copied
  object is checked against its ID and against the history the source listed, and objects
  arrive after those they build on. Nothing is copied that a stored commit builds on, so a transfer does not
  mend a [damaged repository](#check-and-repair). A ref moves only to a commit whose history holds the one it
  points to (a **fast-forward**), so nothing that was published gets lost; any other move raises
  `NotFastForwardError` (`.current`, `.new`): load the fetched tip, then merge the two or
  `rebase(local, remote_tip)`, publish and push again. `merge(remote_tip, local)` is a child of the
  remote tip, so indexes of that version can move on to it with `at`; `merge(local, remote_tip)` is
  one of the local version. Concurrent pushes to one ref never lose a commit: each is either a
  fast-forward of the tip it finds or a `NotFastForwardError`.
- **Cloning into a repository that exists** opens it and brings its refs up to date. All commits
  are copied first, then every move is checked, then the refs move one by one. So a ref that
  diverged (`NotFastForwardError` naming it), or a name that cannot be created beside the refs
  that are there, leaves **every** ref where it was; only commits were added. The moves are
  atomic one by one but not together: if another writer moves a ref between the check and the
  moves, or the copy is cancelled or its process ends, some refs may have moved and others not. Each
  of them holds a whole history all the same: look at `refs()`, resolve what diverged and clone
  again, which continues where it stopped. To switch between complete copies, clone into a fresh
  directory and switch directories.
- Durability: objects and refs are written to a temporary file, synced and renamed into place.
  On POSIX the directory is synced too, and so is the parent of every directory created (the
  repository, object fan-out directories, nested ref directories) and the directory of a deleted
  ref; a write or deletion is reported as done only once these syncs succeed, and a failed sync
  raises `RepositoryError`. (If it was that of a ref, the ref has moved by then, but may be back after a
  crash. So look at it with `get_ref` before you do the same again.) Objects are written after
  those they build on, each durable before the next, so a crash leaves whole files and every stored
  commit's history present. Windows offers no directory sync through the standard library, so
  there the file system's metadata journal is relied upon. An object that another process is
  still writing when this one finds it already stored is made durable by that process. The
  guarantees rely on exclusive file creation and atomic rename, which local file systems
  provide.
- Repositories pickle by path and lock timeout.

### Garbage collection

Commits are never deleted on their own: those of deleted refs, of a `publish` that lost a race or failed
after that, and of histories that `compact_ref` has shortened stay stored until `gc` runs.

- `gc(*, keep_commits=(), min_age_seconds=3600.0, dry_run=False, progress=None)` deletes the commits that no ref
  reaches, and the temporary files that interrupted writers left behind. It returns a `GcReport`:
  the IDs `removed` (sorted), the `freed_bytes` of their objects, how many commits refs and
  `keep_commits` reach (`reachable`), how many others were kept for their age (`recent`) or
  because they are in packs with little garbage (`left_in_packs`), how many commits have a file of their own
  afterwards (`loose`; with many of them, run [`pack`](#packs-for-long-histories)), and how many
  `temporary_files` were deleted.
  With `dry_run=True` it changes nothing and reports what it would delete; both wait for writers that are at work, for at most `lock_timeout` after a temporary file
  has last changed. `progress(n)` is called with the number of commits read so far, those that stay, and its
  exception ends the call. The same from a shell:
  `python -m chronograph gc REPO [--min-age SECONDS] [--keep REF-or-COMMIT] [--dry-run] [--json]`.
- **Pack, too.** Every commit that was stored alone is a file, and thousands of them make copies and collections
  slow. Run [`pack`](#packs-for-long-histories) from time to time, for example with `gc`: nothing else does it
  for a history that grows by a few commits at a time.
- **What stays.** The histories of all refs and of `keep_commits` (a sequence of commit IDs; one ID
  alone raises `TypeError`) stay, with all that was merged into them, and so does every commit
  younger than `min_age_seconds`, with its history. The age of a commit counts from when it was last
  stored, fetched or uploaded to a server (also when it was there already), or from when a ref let go of it. It protects
  commits that are held by their IDs alone: between `store` and `update_ref`, between `fetch` and
  the merge of what it brought, during an upload, or while somebody reads on in the history of a ref
  that has moved. Choose a minimum age longer than such pauses. With `0`, a commit that no ref
  reaches can be gone at any moment; it can be stored again and has the same ID.
- **Commits in [packs](#packs-for-long-histories)** keep their age. A pack is written anew without the
  commits to be deleted if they make up a quarter of its bytes or more; otherwise they stay, with their
  histories, until they do. With a minimum age of `0` every one is deleted. While a pack is written anew, the
  disk holds it twice. A collection needs enough space and a free inode for `gc.lock` before it can
  delete anything. It first deletes what needs no new pack: files, and packs that are
  garbage as a whole. Then it writes the other packs anew one by one, the smallest first, and deletes each old
  one before the next. If space runs out while rewriting a pack, what it has already freed stays free.
  (Only what garbage in a later pack builds on stays until that pack has had its turn, so that whatever
  stops the collection, every stored commit has its history.)
- **Is a commit still there?** `commit_id in repo` tells whether a collection in any process has
  deleted the commit, and `commit_id in remote` asks the server, which looks at its disk. A reader
  that runs for long can ask this without losing anything: `load` goes on returning from memory
  what the handle remembers, whether it is on disk or not. The answer describes the moment of the
  look. `True` can be outdated at once, when another process deletes the commit right after it:
  only a ref that reaches the commit, or an age below the minimum age of every collection, keeps
  it. `False` can be outdated at once too, when another process stores the commit. So to build on a
  commit, do not ask first: `publish` stores again what is missing.
- **Others can read and write during a collection**, in all threads and processes and with any
  minimum age. A commit that a ref reaches is never missing, and `publish`, `update`, transactions,
  `push`, `pull` and clones store again what is deleted before their ref points at it (a hundred
  times and more, before they give up with `CommitNotFoundError`). This needs two things. Every
  process that uses the repository must know about collections, as this library does since version
  0.5. And every process must see the same files at the same time, as on a local file system;
  network file systems that cache directories do not guarantee that, so collect there only while
  nobody else uses the repository.
- Every commit that stays is read and checked against its ID before the first one is deleted. If
  one is damaged (`SnapshotFormatError`) or missing (`CommitNotFoundError`), or a ref cannot be
  read, `gc` raises that error and deletes nothing, because what seems unreachable may be needed
  for the repair. That holds for young commits that no ref reaches, too: `verify(unreachable=True)` names
  every damaged one. An interrupted collection leaves a complete repository, and the next one finishes
  its work. Only one runs at a time: another one waits for `lock_timeout` seconds and then raises
  `RepositoryLockedError`. (It looks every 20 ms, so a program that collects or packs in a loop should pause for longer than that.) If a crash left `gc.lock` behind, the same holds as for the
  [lock file of a ref](#repositories).
- `compact_ref(name, *, keep_last=0)` **shortens the history** of a ref, so that a collection can
  delete the older commits. The version before the last `keep_last` commits becomes the root of a
  new history, with its content, message and time
  ([`without_history`](#endless-histories-without_history)). The last commits are made again on it
  with their changes, messages and timestamps, and the ref moves to the new tip by compare-and-swap;
  if another writer was faster, everything starts again on that writer's tip. The last commits are
  counted from parent to parent. Branches that began after the new root and were merged since are
  made again, too, with their merges. A branch that began earlier belongs to the old history: the
  commit that merged it keeps its changes and becomes an ordinary one, so that a collection can
  delete the branch. A commit ID covers the whole history, so all these commits have **new IDs**: no
  ID ever stands for a history that is not there. Whoever works on the old history is cut off from
  the new one: a `publish` based on it raises `LineageError`, and in a copy of the repository `pull`
  raises `NotFastForwardError` until the copy deletes its own ref. (There is one exception. If the version
  that becomes the root has the content, message and time of the old root, the two are one commit. Then
  the histories belong together, and a `publish` is replayed on the new tip as always.) The old commits stay stored until
  `gc` deletes them, and as long as another ref reaches them.
- **To remove data for good**, for example a dataset committed by mistake: commit its removal,
  shorten every ref whose history holds it, and collect with `min_age_seconds=0`; then do the same
  in every copy of the repository. This deletes files and does not overwrite the storage they were
  in.

### Packs for long histories

A commit that is stored alone has a file of its own, which has to be synced once and opened by every new
process that reads the history. A **pack** holds many commits in one file. Commit IDs, refs and what every
function returns are the same with packs and without them; reading, copying and collecting a long history
take much less time.

- `store`, `publish`, `fetch`, `pull`, `clone_to`, `clone_from` and a server that receives a `push` write a
  pack themselves if they store 64 commits or more at once, with one sync for all. So do
  [`repair`](#check-and-repair), and everybody who needs a history again that a collection is about to delete.
- **Rights.** The directory `packs` belongs to whoever writes the first pack. Run `pack`, `gc` and `repair` under
  the account of the service that writes the repository, not as an administrator or under another account of a
  scheduled task. Who may not write into `packs` stores many commits as files, one by one, which takes longer.
- `pack(*, min_age_seconds=3600.0, progress=None)` is for a history that grows by a few commits at a time. It writes the
  commits that have files of their own into a new pack, except those younger than `min_age_seconds` (the
  age is that of the [garbage collection](#garbage-collection), and a commit keeps it). It returns a
  `PackReport`: how many commits it has `packed`, how many packs it has `joined` into the new one, and how many
  `packs` there are now. `progress(n)` is called with the number of commits written so far. Packs are joined so that each holds more commits than all smaller ones together,
  so there are few: at most 20 for a million commits. Call it now and then, for example every hour, before `gc`.
  From a shell: `python -m chronograph pack REPO [--min-age SECONDS] [--json]`.
- Others can read and write meanwhile, in all threads and processes, and a handle that was open before finds
  the commits in their new places. Only one of `pack`, `gc` and `repair` runs at a time
  (`RepositoryLockedError` after `lock_timeout`). A file is deleted only when the pack that holds its commit is
  safely on disk. If `pack` fails or is interrupted at any moment, everything is still there, and the next one
  does the rest. A file that cannot be deleted, for example because another program has it open, stays, and
  `left` in the report counts such files. The next run tries again.
- **Clocks.** A commit that was stored while a clock was ahead has a time still to come, and a collection keeps it
  as young until then. When it gets into a new pack, that time becomes now.
- A file whose commit is damaged is not packed, unless a pack holds the commit intact, and a pack with a damaged index is not joined: both
  wait for [`repair`](#check-and-repair).
- **Older versions.** With its first pack a repository changes its [format](format.md#packs), and versions of this
  library before 0.5 refuse it with a message that says so. That does not go back. A repository into which only a
  few commits at a time are stored and that nobody packs stays readable for them.

### Check and repair

A stored commit has its whole history, and `store`, `publish` and all transfers rely on that: they stop at the
first commit that is there. A disk can lose a file or change it all the same. Then these functions report
success, and the hole stays until somebody reads that commit.

- `verify(*, commit_id=None, unreachable=False, progress=None)` reads every commit that a ref reaches, or the history of
  `commit_id`, and checks each: its content against its ID, its format, and whether the commits that it
  builds on are stored. It changes nothing and returns a `VerifyReport`: `ok`, the number of `intact`
  commits, the IDs that are `missing` (sorted), the `damaged` ones (a dict from the ID to what is wrong), and
  in `refs` which refs lead to which of them. `damaged_refs` has the refs that hold no commit ID, with what is wrong;
  the others are checked all the same. `files` names damaged files from which no commit is lost, with what is
  wrong: a [pack](#packs-for-long-histories) whose index is damaged or cut off (its commits are found without
  it), or a second copy of a commit that is intact elsewhere. A `commit_id` that is not stored is one that is missing.
  A check takes as long as reading all these files. `progress(n)` is called after each commit with the number
  of commits looked at so far, and its exception ends the call, as does a
  [cancelled block](#cancellation).
- **What is behind a hole is not known.** Nothing tells what a missing or damaged commit builds on. What only
  that leads to is neither counted nor checked until the commit is mended.
- **What it does not check.** A commit can be intact and still not fit its parent, if a program has forged
  it: only `load` through a fresh handle tries that. Commits that no ref reaches are checked only with
  `commit_id`, or all of them with `unreachable=True`: `gc` needs the young ones intact, and `repair` does not
  mend them. A file that cannot be read for a reason that says nothing about its content (a missing right) raises
  `RepositoryError`.
- `repair(source, *, progress=None)` puts back what `verify` finds on the histories of the refs and `source` has: another
  `Repository`, a `RemoteRepository`, or a `Snapshot`, which has its own history. The refs of `source` do not
  matter, and it may be damaged itself, in other places. It lists the history of what is broken, so a lost
  pack comes back in a few requests and as a pack. Every commit is checked before it is written, and
  the commits it builds on are checked and mended, too, so one call mends what is behind a hole. The
  file of a damaged commit is replaced in one step and never deleted before the good one is there. A pack is
  never changed: a new one takes its place, and the damaged one is deleted then, unless it may still hold
  something that is missing. No ref moves. The `RepairReport` has the IDs in `mended`, the names of the
  replaced files in `files`, and in `left` the report of what is still missing or
  damaged. A damaged ref stays there: nobody but you knows where it has pointed. Set it again with `update_ref`
  after its file is deleted. `progress` is that of `verify`.
- Others can read and write during both. A repair and a garbage collection wait for each other
  (`RepositoryLockedError` after `lock_timeout`): `gc` deletes nothing while a commit that it needs is
  missing or damaged. A repair that is stopped has mended a part, and the next one does the rest.
- From a shell: `python -m chronograph verify REPO [--commit COMMIT | --unreachable] [--json]` and
  `python -m chronograph repair REPO SOURCE [--json]`, where `SOURCE` is a path or a URL. The exit status is 1 if
  something is wrong and stays wrong. On a terminal these two, `gc` and `pack` write every few seconds to the standard
  error how many commits they have looked at.
- **Backups.** `clone_to` copies a repository while others use it: every ref of the copy has its whole history. A copy
  of the directory by other means does not promise that. During a `pack` or a `gc` it can miss the old pack, which
  is deleted before it is read, and the new one, which was not there when the directory was listed. So copy the
  directory only while nobody uses the repository, or run `verify` on the copy, and `repair` it from the original.

### Replication over HTTP

- `repo.serve(host="127.0.0.1", port=0, *, token=None, read_token=None, tokens=None, check=None)` serves a repository
  from background threads and returns a `RepositoryServer` (`.url`, `.address`, `.running`, `stop()`,
  `drain(timeout=30.0)`, `wait(timeout=None)`, a context manager that stops it on exit). Port 0
  picks a free port; the default host accepts local connections only. An empty host raises
  `InvalidValueError`. With a `token` (visible ASCII
  without spaces), every request must send it as `Authorization: Bearer <token>`. A `read_token`
  allows reading only, for replicas, fetchers and analysts: with it a client can `fetch`, `pull`,
  `clone_from` and read refs, while a `push` raises `RepositoryError` and changes nothing; without
  a `token` beside it nobody can write. `tokens={"ann": ..., "build": ...}` gives each user a token of their own that
  allows reading and writing (Rust: `ServerOptions::with_user`). A client sends only its token, as before, and the
  server knows the name that belongs to it, which a `check` can ask for. To lock somebody out, start the server
  again without that token; the others keep theirs. Whoever uses `token` or `read_token` has no name. All tokens
  have to be different, a name is any text that is not empty, and `tokens` without an entry is refused if there is
  no other token, because everybody could write then. `GET /healthz` needs no token and says only whether the
  server is ready (`200` and `ok`, else `503`), for load balancers and orchestrators. `stop()`
  stops accepting connections and closes idle ones (requests in progress complete on their own threads); `drain()` also
  refuses the requests not executing yet (clients retry them), and waits
  up to `timeout` seconds for the requests being executed, ref updates and lock files included,
  returning whether they all completed. `check` [decides about every push](#a-server-that-checks-what-is-pushed).
  From a shell,
  `python -m chronograph serve REPO [--host H] [--port P] [--init]` drains on Ctrl+C, SIGTERM
  or, on Windows, Ctrl+Break or console close. It waits at most 30 seconds before it exits
  (exit status 1 if requests had to be abandoned; Windows may end the process earlier on
  console close). It prints the URL as its first line, and takes the token from the environment variable
  `CHRONOGRAPH_TOKEN` (`--token-env` names another, `--read-token-env` that of the read token, and
  `--user-token-env ann=VARIABLE`, once for each user, that of a user), so
  none appears in process listings. A token that is missing never turns the protection off: a
  variable named with one of these options that is not set, or any of them when it
  is empty, ends the command with status 2 before it opens a port, and so does a `--host` that
  other machines can reach when there is no token, unless `--allow-no-token` says that this is
  meant.
- `RemoteRepository(url, *, token=None, timeout=30.0, context=None)` names a served repository
  (`http://host[:port][/prefix]`, or `https://` for [a proxy with TLS](#a-proxy-with-tls-in-front-of-a-server),
  port 443 if none is given; the host is a name or IPv4 address of ASCII letters, digits, `.`,
  `-` and `_`, or an IPv6 address in brackets, and anything else raises `InvalidValueError`); it
  connects only when used, and every `push`, `fetch`, `pull` and `clone_from` accepts it in place
  of a `Repository`. `refs()` and `get_ref(name)` read the remote refs, and `commit_id in remote`
  (Rust: `remote_has`) asks whether a commit is [still there](#garbage-collection). Network failures, a wrong
  token and unexpected replies raise `RepositoryError`; errors the server reports
  (`NotFastForwardError`, `PushRejectedError`, `CommitNotFoundError`, `RefNotFoundError`, `RepositoryLockedError`, ...)
  arrive as themselves. A push checks that the ID acknowledged is the one sent. If the
  connection broke after the client had begun to send the request, and a retry reports `NotFastForward`, the push
  still succeeds if the reported tip's history includes the commit pushed. (If no connection came about, the
  server cannot have moved the ref, and the error is raised.) `timeout` is how long a request waits
  for the server: to connect, and then
  for all pauses together. Every KiB moved earns one second of it back, so a large transfer may
  take longer than the timeout, but a server that sends a byte (or an interim response) now and
  then cannot hold a client. After an answer the connection stays open: the next request uses it if it comes within
  10 seconds, and saves the time for a new one and its handshake. A
  `RemoteRepository` (Rust: with its clones) keeps up to four of them, for threads that share it, and uses the newest
  one first. They are closed when the object goes or, if they have become too old, with
  the next request. Copies, other processes and pickled copies have
  connections of their own. Answers may be chunked, as proxies do; contradictory lengths,
  oversized answers and unknown transfer codings raise `RepositoryError` ([what a client
  accepts](format.md#replication-protocol)). A redirection does, too, and names the other address: use that one as the
  `url` if it is right. A pickled `RemoteRepository` contains its token in
  plain text (a worker process could not use it otherwise), so keep such pickles as secret as the
  token, or create the object where it is used.
- The server checks every object it receives exactly like a local repository (its content must hash
  to its ID and decode, and the commits it builds on must be stored) and moves refs only by
  fast-forward, under the same lock files as local writers, so local processes and remote clients
  can write to one repository at the same time.
- A transfer lists the source's history in pages of 16, 32, 64, ... commits, doubling up to 4096,
  until every line of descent has met a commit the destination stores, then copies the missing
  commits, each after those it builds on, in batches of at most 4096 objects. A page that names a
  commit twice, or ends before it is full although commits follow, cannot belong to a history and
  raises `SnapshotFormatError` at once; one transfer copies at most 2²⁴ (16,777,216) commits
  (`LimitExceededError`), so a source whose listing never ends is given up. A batch read stops once
  it holds 64 MiB of objects, so its last object can take it past 64 MiB; an upload stays within
  about 64 MiB, objects and their framing included, and an object larger than that travels alone.
  Each page and each batch is a request to the remote side, so the number of requests grows with the
  history copied: the first 9 pages list 8,176 commits and every further page 4,096, and copying
  takes at least one batch per 4,096 commits, more when the objects are large (a million missing
  commits take 252 pages and at least 245 batches). After merges, pages can overlap and there may be
  a few more. The [protocol](format.md#replication-protocol) gives the exact rules.
- The [protocol](format.md#replication-protocol) is plain HTTP/1.1, and the server has no TLS. Across
  untrusted networks, serve on the loopback behind a proxy with TLS (below) or an SSH tunnel; the
  client accepts a path prefix for proxies that route by path. The server bounds what clients can
  make it hold: at most 64 connections at a time (a further one takes the place of the one that has waited
  longest for its next request, else of the one that has sent nothing for longest since it came, if that is more than a
  second, or gets `503` if there is none; clients retry it, and
  connections that break before the response is complete, up to five attempts with doubling pauses,
  which is safe because every request of the protocol is idempotent), 16 KiB of headers sent within
  30 seconds, 4096 IDs per list, 4 GiB per upload, and connections that stall for 60 seconds, or
  stay below 1 KiB per second after that, are dropped; it checks the token, the path and the
  declared size before it reads a body.
- Replication copies histories between machines; it does not shard one graph: every repository
  holds whole histories, and every snapshot is computed on one machine.

#### A proxy with TLS in front of a server

The server listens on the loopback, `python -m chronograph serve /data/graphs --port 9000`, and a proxy on the
same machine has the certificate. With nginx:

```text
server {
    listen 443 ssl;
    server_name graphs.example.org;
    ssl_certificate     /etc/ssl/graphs.example.org.pem;
    ssl_certificate_key /etc/ssl/graphs.example.org.key;

    location / {
        proxy_pass http://127.0.0.1:9000;
        proxy_http_version 1.1;
        client_max_body_size 4g;       # what the server takes; the default of 1 MiB refuses larger uploads
        proxy_request_buffering off;   # uploads go through as they come, not into a file first
        proxy_buffering off;
        proxy_read_timeout 300s;       # longer than a check of the server takes
        proxy_send_timeout 300s;
    }
}
```

Caddy gets the certificate itself and buffers no requests:

```text
graphs.example.org {
    request_body {
        max_size 4GiB
    }
    reverse_proxy 127.0.0.1:9000 {
        flush_interval -1
        transport http {
            response_header_timeout 5m
        }
    }
}
```

- Clients use `RemoteRepository("https://graphs.example.org", token=...)`, and the commands take the same
  URL. In Python the connection is one of the `ssl` module, which is imported when the first `https://` URL is
  used. `context` is an `ssl.SSLContext`. The default is `ssl.create_default_context()`, which checks the
  certificate and the name of the host against the authorities that the system trusts.
- For an authority of your own, use `context=ssl.create_default_context(cafile="authority.pem")`, or
  `--ca-file FILE` for the commands; then no other authority is trusted. For a server that asks for the certificate of
  the client, call `load_cert_chain` of the context, or give the commands `--cert FILE` and `--key FILE`. The commands have no option that turns
  the check off.
- The check comes before the request. A certificate that fails it is a `RepositoryError` with the reason of
  OpenSSL, after one attempt, and neither the token nor anything else has been sent.
- The handshake may take as long as `timeout`, beside the time for the connection. `cancellation()` and Ctrl+C
  end it like any other waiting. Requests that follow each other share a connection and so one handshake, if the
  proxy keeps connections open.
- A `context` with an `http://` URL is an `InvalidValueError`. A `RemoteRepository` with a `context` cannot be
  pickled, because an `SSLContext` cannot.
- In Rust, `RemoteRepository::with_connector(url, connector)` takes `https://` URLs. The crate has no TLS
  library: the `Connector` opens the connection with that of the application, and has to check the certificate.
  A `TcpConnector` gives it the TCP connection below, from the address of the host that has answered last time.

#### A server that checks what is pushed

`repo.serve(check=check)` calls `check(push)` before a client moves a ref. The `Push` says what is asked for: `name`
is that of the ref, `held` the snapshot that it holds (`None` for a new ref), `pushed` the one that it would get,
and `user` the name in [`tokens`](#replication-over-http) of the token that the client has used (`None` if that
token has no name, or if there is none). If the check returns `None` or `True`, the ref moves. A later version may
add to the `Push`. Rust: `ServerOptions::with_check`, with a `&Push`.

- **To refuse**, raise `ValueError` or a `ChronographError`. The client gets a `PushRejectedError` with `name`
  and the text of the exception as `reason` (at most 32 KiB of it), and the ref stays where it was. `False`
  refuses, too, without a reason. No client tries again by itself.
- **Everything else is a failure of the check**, no judgment: other exceptions, another result, and of the
  exceptions of the library `RepositoryError`, `CommitNotFoundError`, `RefNotFoundError`, `SnapshotFormatError`,
  `LimitExceededError` and `ComputationCancelledError`, which speak of the server and not of the graph. The ref does not move, either, and the client gets a `RepositoryError`
  that says only that the check failed. The exception goes to `sys.unraisablehook`, which prints it on the
  server, and the server goes on.
- The check runs once for each move, when the commits are stored and before the ref is locked. If the ref has
  moved when the check is done, it is asked again with what the ref holds then. So a long check keeps nobody
  from pushing to other refs. Several can run at the same time, on several threads.
- It sees the version that is pushed, not each commit on the way to it. It is not asked if the ref already
  holds the commit.
- **Only moving a ref is checked.** Whoever has a token that allows writing can store commits, and everybody with a
  token can read every ref: names decide who may push where, not who may see what.
- **The client waits for the check**, and its `timeout` (and that of a proxy) must be longer than the check
  takes: nothing is sent in between to keep the connection alive. A `with cg.cancellation(timeout=...)` in the
  check limits its time; then it has failed, and the ref stays. A client that gives up earlier raises
  `RepositoryError` and does not know the outcome, while the check goes on, and the ref moves if it accepts.
  Pushing again tells, and asks no second time if the ref has moved.
- The commits of a push that was refused stay in the repository, without a ref, until `gc` deletes them.
- **The server loads both versions into its memory**, the first time with their whole history. It keeps what the
  refs hold after a check, because the next push builds on it, and nothing that was refused. So an index that the
  check has made of the version accepted last can follow with `at` if its
  `version_id` is that of `held`. It is another one if somebody else has moved the ref, after a new start, and
  when all these versions together have more than ten million nodes and edges: then the server lets go of the
  refs that were pushed to longest ago.
- The server object owns the check. After `stop()` or a `with` block, pushes in progress still get their answer.
  If the object is just dropped, one that has yet to be checked fails.
- **Only clients of the server are checked.** Whoever has the files, such as another `Repository` for the same
  directory, moves refs without being asked; `publish` and `transaction` have [their own `check`](#repositories).

`python -m chronograph serve REPO --shapes FILE` is this for [SHACL](shacl.md): a push to any ref is refused
unless the default graph of the version conforms to the shapes in the file (an RDF document, read once at
the start). The reason names the first three results. Named graphs are not validated, and a graph that is
not RDF is refused, also one with weights, attributes of nodes, or nodes without a triple. The
[recipes](recipes.md#a-server-that-refuses-what-breaks-the-rules) have an example.

- The validation of the version accepted last [follows](shacl.md#incremental-validation) to the next one, as described above, so a push takes the
  time of its change. The first check of a ref looks at the whole graph, and so does one after somebody else has
  moved the ref.
- `--shapes-import IRI=FILE` gives a file that the shapes [import](shacl.md#shapes-graphs-that-import-others). An import that is
  missing is an error (exit status 2, before the server listens), because the check would let more pass than its
  author wanted. `--format`, `--base`, `--contexts` and `--expand-context` say how to read the shapes.
- For each refusal the server writes a line to its standard error: `refused a push to main: ` and the first two lines of
  the reason.

## Interoperability

- `from_edges(edges, *, directed=True, nodes=(), default_weight=1, message="", multigraph=False)`
  builds the root of a new lineage from `(u, v)` pairs, `(u, v, weight)` triples and
  `(u, v, weight, attrs)` quadruples (with `multigraph=True`, each one a parallel edge). An item can
  be any sequence, also a row of a NumPy array. A text, a `set` or a mapping is a `TypeError`: `"ab"` is
  not the edge from `a` to `b`. The first item that is wrong is the one reported. As in `from_networkx`
  and `from_arrow`, a wrong `default_weight` is an error even if no edge uses it.
- `from_networkx(g, *, weight="weight", default_weight=1, node_id=None, attributes=False,
  message="")` converts a NetworkX `Graph`, `DiGraph`, `MultiGraph` or `MultiDiGraph` (the last two
  into multigraphs, keys converted with `str`); node IDs must
  be strings unless `node_id` maps them (for example `node_id=str`; a mapping that is not
  one-to-one raises `DuplicateNodeError`). Weights must be integers. With `attributes=True` every
  other node and edge attribute is copied (NumPy scalars and arrays become built-in values, but times
  are a `TypeError`; `None`
  values are skipped; graph-level attributes are not copied).
- `to_networkx(snapshot, *, weight="weight")` returns a new `DiGraph` or `Graph` (`MultiDiGraph`
  or `MultiGraph` for a multigraph, with keys) with all attributes; weights go to the `weight` edge
  attribute (`weight=None` leaves them out, and an edge attribute with the same name raises
  `InvalidValueError`).
- The package registers itself as the backend `chronograph` of NetworkX ([page](networkx.md);
  [decision 117](decisions.md)). A function that it offers gives what NetworkX gives for the same graph: type, keys,
  order, values and errors. What it cannot give so, it refuses with a reason, and NetworkX runs the call or raises.
  A snapshot in the place of a graph stands for `to_networkx(snapshot)`: its nodes are its IDs in their order, and
  every node lists its neighbors in that order. A conversion is kept with its NetworkX graph by NetworkX's
  protocol, so it ends with every change that NetworkX learns of.
- `from_arrow(edges, nodes=None, ...)` and `to_arrow(snapshot, ...)` convert tables, and so the data
  frames of Polars, pandas and others; see [Arrow tables](#arrow-tables).
- `to_csr(snapshot, *, weight=None, reverse=False)` gives the edges as arrays in compressed sparse rows, a
  `CsrArrays`, to SciPy, NumPy and the libraries that build a graph from arrays. A node is its position
  among the sorted IDs (`nodes`), as in the [view](#algorithm-library-cache) that the library runs on and
  that the arrays are copied from. `indptr` (`int64`), `indices` and `rows` (`int32`) and `weights` are
  read-only `memoryview`s of plain memory. The weights are the exact `uint64`; with `weight`, the values of
  that edge attribute as `float64`, read as by the [functions with that
  argument](library.md#fractional-and-negative-costs). With `reverse`, the rows have the edges that arrive.
  An undirected graph has each edge in two rows (a self-loop in one), and a multigraph an entry per
  connected pair, with the smallest weight. `to_scipy()` makes a `scipy.sparse.csr_array`.
- NetworkX, PyArrow and SciPy are optional and imported only by the functions that need them.
- RDF: `chronograph.rdf` reads and writes N-Triples, N-Quads, Turtle and TriG (RDF 1.2) and
  [JSON-LD 1.1](rdf.md#json-ld-11) as directed multigraphs (every triple a parallel edge keyed by its
  predicate), converts graphs of rdflib in both directions and canonicalizes with RDFC-1.0; see
  [RDF](rdf.md) for the mapping.
  Serialization and canonicalization keep graph names unless `graph` selects graphs to merge
  into one default graph. Each triple occurs once, including the selected graphs' reifier triples.
  JSON-LD expansion and compaction can work directly on documents without converting to RDF,
  and use only the contexts supplied by the caller. JSON-LD and RDF/XML readers
  ignore omitted statements by default, or report the total and first 100 omissions or reject the
  first as a syntax error before importing anything. The writer uses full IRIs by default.
  With a context it shortens names and values without discarding unmatched data. It
  rejects triple terms and directional language-tagged literals, which JSON-LD 1.1 cannot express.
  `chronograph.sparql` queries such snapshots and updates such workspaces with SPARQL 1.1,
  atomically. Query parameters also bind variables in every operation of an update, including
  ground data and graph names. Date functions and casts extend SPARQL to `xsd:date` where the
  requested part exists; see [SPARQL](sparql.md).
- Ontologies: `chronograph.ontology` reasons over such snapshots with RDFS and OWL 2 RL (a
  `Reasoner` is a Datalog index with the same `at(target)` rules), aligns and repairs ontologies
  and integrates them with provenance; see [Ontologies](ontology.md).

### Arrow tables

`from_arrow` makes the graph that adding the nodes of the one table and then the edges of the other row
by row would make, with the ends of an edge added as nodes where they are missing. The order of the
rows does not matter to the content, except that automatic keys of parallel edges are given in
that order. What a cell means depends on its column:

| Column | A value | No value (null) |
|---|---|---|
| source, target, ID | a nonempty string | `InvalidNodeIdError` |
| weight | an integer in `0..=2**64 - 1` | `default_weight` |
| key (`multigraph=True`) | a string | an automatic key |
| any other | an attribute, as below | the attribute is not set |

| Arrow type of an attribute | Value |
|---|---|
| `bool` | `bool` |
| `int8` to `int64`, `uint8` to `uint64` | `int`; above `2**63 - 1` a `LimitExceededError`, as for every attribute |
| `float16`, `float32`, `float64` | `float` with the same value; the payload of a NaN is kept |
| `string`, `large_string`, `string_view` | `str` |
| dictionary-encoded (Polars `Categorical` and `Enum`, pandas `category`) | the value of the entry |
| `list`, `large_list`, `fixed_size_list`, `list_view`, `large_list_view` | `list`; an item without a value is `None` |
| `struct` | `dict` without the fields that have no value |
| `map` with string keys | `dict`; an entry without a value is `None`, and a repeated key an `InvalidValueError` |
| `null` | not set |
| dates, times, durations, decimals, binary data, unions, run-end encoded and extension types, maps with other keys, structs with two fields of one name, and what is nested deeper than attribute values (32 levels, 30 for parallel edges) | `TypeError`, also inside lists and structs |

- The types of both tables are checked before the first row is read. Every column can be
  dictionary-encoded, and so can the entries of its dictionary, which counts as a level of nesting. One
  of type `null` has no value in any row. Floats are no weights even if they are whole: pandas makes
  floats of integers where a value is missing, unless the column has its type `Int64`.
- A field of a struct that has no value is left out of the `dict` rather than kept as `None`: tables fill
  up all fields that any row has, so the values of one row would otherwise change when another row
  brings a new field.
- The index of a pandas data frame, or each level of it, is a column if it has a name, also a range. A
  level without a name is ignored, whatever it holds, and one with the name of a column is an
  `InvalidValueError`, like two columns with one name. A PyArrow table that was made from a data
  frame has the columns that it shows, except those of levels without a name (`Table.from_pandas`
  makes a column of a range only with `preserve_index=True`).
- What pandas calls missing (`isna()`: `None`, `pandas.NA`, `NaT`, a `NaN` of any type of number) is no
  value, also within the lists and dicts of a column of Python objects. In a column of an Arrow type, a
  `NaN` is a value.
- A column of Python objects gets one type, and so does every place within its cells: the items of all
  lists there, and the values of all dicts for one key. An object counts as what it stands for: NumPy's
  scalars as the equal `bool`, `int` or `float`, and lists, tuples and NumPy's arrays as lists. PyArrow's
  scalars are a column of their type if all there have the same one, and otherwise objects, too. An integer
  next to floats becomes the equal float. A `TypeError` names the column if there is no common type: for
  other mixtures, for an integer next to floats that is equal to none, for sets, which have no order, and
  for a dict with a key that is no string or with two keys of the same characters.
- The labels of a `MultiIndex` keep their type if some rows have none, whereas a column or an index of
  NumPy's integers consists of floats in pandas already once an entry is missing. A name that is no
  string is read as text (`1` as `"1"`).
- The names of columns and fields are taken as they are, also with a NUL in them: tables, batches and
  readers of PyArrow and data frames of pandas are read directly. In an Arrow stream between two
  libraries, a name ends at its first NUL. So in a data frame of Polars or a relation of DuckDB, such a
  name of a column or of a field in it is an `InvalidValueError`. The same holds for the columns of any
  other object that lists them in `columns` or `column_names`; without that, the cut cannot be noticed.
  Other libraries that read a table of `to_arrow` may cut the name as well.
- An error in a cell or row is that of the first bad row of the table; nodes are read before edges.
- A table that PyArrow cannot convert is a `TypeError`. What the table itself raises comes through
  unchanged: when it makes its stream, when an array of a pandas extension type converts itself, or in the
  batches of a PyArrow reader. Between two libraries an Arrow stream passes on nothing but the text of an
  error, so an exception in the batches behind one arrives as an error of PyArrow with that text.

`to_arrow` writes `string` and `uint64` columns for the names and the weights and infers one type per
attribute: `bool`, `int64`, `double`, `string`, `list` of one such type, or `struct` with a field for
every key that occurs. It converts nothing: values of different types in one attribute (`1` and `2.5`),
and `None` in a `dict`, which a struct cannot tell from a missing field, are an `InvalidValueError`
that names the attribute, the place in it and the edge or node. Therefore `from_arrow(*to_arrow(s),
directed=s.directed, multigraph=s.multigraph)` has the content of `s`, to the last bit. So have the
data frames that `to_pandas(types_mapper=pandas.ArrowDtype)` makes of the tables; without the argument
pandas turns the integers of a column with a null into floats. A column whose
texts or lists exceed the 2 GiB that one Arrow array can address consists of several arrays, and a
table of a billion cells or more of which fewer than one in a thousand would have a value is a
`LimitExceededError`.

## Errors

Every error Chronograph reports for an invalid operation, that is every core error in the table
below, is a `ChronographError` and also an instance of the built-in exception in parentheses, so
code written against the built-ins keeps working. Two kinds of exceptions are not
`ChronographError`s: arguments of the wrong type raise the built-in `TypeError` (the first rows),
and exceptions raised by your own code that Chronograph runs (an iterable being consumed, `items()`
of a mapping, `__index__` or `__float__` of a number, `__arrow_c_stream__` of a table, the function of
`local_index`, the `edit` function of `Repository.update`) propagate unchanged.

An `int` parameter such as a size, a limit, a seed, a timestamp or an edge weight also takes an object
that Python takes for an int (`operator.index`): one whose type has `__index__`, as NumPy's integers do.
Weights exclude `bool` and floats, even `3.0`. The same rule for integers
holds for a bound in time, the position of a variable or constraint of a linear program (also as a key
of a sparse row) and the estimates that a heuristic returns to A*. A `float` parameter takes one whose
type has `__float__` or else `__index__`; the `cutoff` of real costs asks for `__index__` first, because
it compares an int exactly. An attribute of the object with such a name does not count.
The annotations tell these parameters apart: `SupportsIndex`, `chronograph.typing.FloatInput`, and `int`
or `float` for a number that must be one itself.
Numbers in attribute values, query parameters or Datalog facts must be `int` or `float`
objects themselves; those of a [linear
program](linear-programming.md) may also be what Python takes for an int, alone or as the parts of a
`Fraction`. An instance of a subclass of
`int` or `float` is the number it stores; methods such as `__int__` or `__lt__` that the subclass
overrides are not asked.

An instance of a subclass of `str` is likewise its characters, whatever its class says about equality,
hashes or formatting. A constant of a class that inherits from `str` and `Enum`, an `rdflib.URIRef`
and the plain text name the same node, also in `PageRankResult.score`, in the `column` of a result
and as the keys of a mapping, and what is returned is always a plain `str`.
If two keys have the same characters in a mapping stored as a value, query parameters or RDF
prefixes, the second raises `InvalidValueError` rather than replacing the first.

For positional inputs, a `str`, `bytes`, `bytearray`, mapping or set raises `TypeError`. This
includes each edge of `from_edges`, each correspondence of an alignment, a Datalog fact,
`keep_commits`, versions in a timeline, paths, degree sequences, block sizes, the probability
matrix and its rows, the commodities of a flow and the objective, constraints, bounds and dense
rows of a linear program. A sparse row is explicitly a mapping from index to coefficient.
`from_edges` accepts a set of edges but not a mapping, which would lose its values.
Where an iterable is accepted, a generator still works.

Static algorithms reject repeated mapping keys after conversion to node IDs, ordered pairs
of IDs or integer layers (`InvalidArgument` in Rust, `InvalidValueError` in Python). This
also applies to the node IDs in `PageRankResult` and `LabelPropagationResult`.

The items of an iterable and the entries of a mapping are read one by one: each is converted, with
everything in it, before the next one is asked for. So a generator, a sequence or a mapping of your own
may make them all in one list, dict or number. A `dict` counts as it is when its reading begins, unless its
class overrides `items()`: that method gives the entries then, as for every other mapping.

| Situation | Rust `Error` | Python |
|---|---|---|
| Non-`str` ID, `bool` or another type where a number is expected (`weight=True`, `seed="7"`), another type where a `bool` or a name is expected (`attributes="false"`, `weight=3` in `to_networkx`), wrong tuple shape | (type system) | `TypeError` (built-in) |
| Unsupported attribute value or non-`str` attribute key | (type system) | `TypeError` (built-in) |
| Empty node ID where a node is created or named by a change set (lookups treat `""` as an unknown ID) | `EmptyNodeId` | `InvalidNodeIdError` (`ValueError`) |
| Negative weight | (type system: `u64`) | `InvalidWeightError` (`ValueError`) |
| Weight above `2**64 - 1`, attribute integer outside 64 bits, and every other number that the type of its argument cannot hold: a timestamp outside 64 bits, a negative size, limit or seed, an `int` too large for a `float`. (`InvalidValueError` for `max_iterations` of `pagerank` and `label_propagation`, a variable index of `linear_program` and a degree of `havel_hakimi_graph`) | (type system) | `LimitExceededError` (`OverflowError`) |
| Null attribute, attribute value nested more than 32 levels, other invalid argument values (for example a parameter outside its range) | `InvalidArgument` | `InvalidValueError` (`ValueError`) |
| Existing node / edge | `NodeExists`, `EdgeExists` | `NodeExistsError`, `EdgeExistsError` (`ValueError`; `.node` / `.edge`) |
| Existing parallel edge key | `ParallelEdgeExists { u, v, key }` | `ParallelEdgeExistsError` (`EdgeExistsError`; `.edge`, `.key`) |
| Duplicate inside a batch | `DuplicateNode`, `DuplicateEdge`, `DuplicateAttribute` | `DuplicateNodeError`, `DuplicateEdgeError`, `DuplicateAttributeError` (`ValueError`) |
| Missing node / edge | `NodeNotFound`, `EdgeNotFound` | `NodeNotFoundError`, `EdgeNotFoundError` (`KeyError`; `args[0]` is the ID or the `(u, v)` pair) |
| Missing parallel edge | `ParallelEdgeNotFound { u, v, key }` | `ParallelEdgeNotFoundError` (`EdgeNotFoundError`; `.edge`, `.key`) |
| Removing an attribute that is not set | `AttributeNotFound` | `AttributeNotFoundError` (`KeyError`; `.node` or `.edge`, `.key`) |
| Unrelated lineages, `at` to an ancestor or sibling, a version that the snapshot's history does not contain (`ancestor`, `amend`, `revert`) | `UnrelatedLineage`, `NotDescendant`, `NotInHistory { version, snapshot }` | `LineageError` (`ValueError`) |
| A `timeline` fails at a target not already named by `NotDescendant`, or a history at a later version than its first | `AtVersion { version, source }` | the exception of `source`, with the version ID |
| `at` to a version without the root | `SourceMissing` | `SourceMissingError` (`ValueError`; `.node`) |
| `MaxFlow.at` to a version without the sink | `SinkMissing` | `SinkMissingError` (`ValueError`; `.node`) |
| `diff` of indexes with different roots, directions or sinks; `changes` between versions of different queries, programs, validations or reasoners | `SourceMismatch`, `DirectionMismatch`, `IndexMismatch(message)` | `IndexMismatchError` (`ValueError`) |
| Operation for the other graph kind, or two graphs of different kinds compared (`diff_by_content`) | `RequiresUndirected`, `RequiresDirected`, `RequiresSimpleGraph`, `RequiresMultigraph`, `DirectednessMismatch` | `GraphKindError` (`ValueError`) |
| Directed cycle in `topological_sort` | `NotAcyclic { cycle }` | `NotAcyclicError` (`ValueError`; `.cycle`) |
| Cycle of negative cost under real-valued costs | `NegativeCycle(cycle)` | `NegativeCycleError` (`ValueError`; `.cycle`) |
| Invalid serialized data, corrupted repository object or ref | `InvalidFormat` | `SnapshotFormatError` (`ValueError`) |
| Malformed [query](query.md) text, or a clause that changes the graph in `query` (rather than `execute`) | `QuerySyntax { message, position }` | `QuerySyntaxError` (`ValueError`; `.position`) |
| A step of a [Cypher query or statement](query.md#results-and-errors) above `max_rows` | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Malformed, unsafe or unstratifiable [Datalog](datalog.md) program | `QuerySyntax { message, position }` | `QuerySyntaxError` (`ValueError`; `.position`) |
| Datalog evaluation above `max_facts` or `max_work` | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Malformed [RDF](rdf.md) document (or one that is not UTF-8) | `RdfSyntax { message, line, column, offset }` | `RdfSyntaxError` (`InvalidValueError`, `ValueError`; `.line`, `.column`, `.offset`) |
| [RDFC-1.0](rdf.md#canonicalization) canonicalization or [JSON-LD](rdf.md#json-ld-11) expansion past its work limit | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Ill-formed [SHACL](shacl.md) shapes graph (a [recursion through a negation](shacl.md#recursive-shapes) and queries that cannot be used included), a validation that one of its queries ends with `?failure`, invalid `sh:pattern` or regular expression | `InvalidArgument` | `InvalidValueError` (`ValueError`) |
| Malformed or invalid [SPARQL](sparql.md) query or update request | `QuerySyntax { message, position }` | `QuerySyntaxError` (`ValueError`; `.position`) |
| SPARQL evaluation above `max_solutions` | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Approximate PageRank that needs more than 2³² pushes | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Conflicting change set or merge | `MergeConflict(conflicts)` | `MergeConflictError` (`ValueError`; `.conflicts`) |
| Merge of branches that merged each other about 100 times and both changed one element each time, without a conflict | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Library function with a dense matrix, a list of answers or a new graph that there is no memory for | `LimitExceeded(message)` | `LimitExceededError` (`OverflowError`) |
| Change sets that do not compose (`Diff.then`) | `IncompatibleDiffs` | `InvalidValueError` (`ValueError`) |
| Commit that does not apply during `rebase` or `amend` | `ReplayConflict { version, conflicts }` | `ReplayConflictError` (`MergeConflictError`; `.version_id`, `.conflicts`) |
| Commit whose timestamp is earlier than the time of its parent, also after a replay | `TimeOrder { version, timestamp, parent }` | `TimeOrderError` (`InvalidValueError`; `.version_id`, `.timestamp`, `.parent_time`) |
| Path that is not a repository, file-system failure, unreachable remote, wrong token | `Io { path, message, raw_os_error }` | `RepositoryError` (`OSError`, with `errno` when the OS supplies an error code) |
| Ref lock held longer than `lock_timeout` | `Locked(path)` | `RepositoryLockedError` (`RepositoryError`, `TimeoutError`) |
| Commit not in the repository | `CommitNotFound(id)` | `CommitNotFoundError` (`KeyError`; `.commit_id`) |
| Ref that does not exist | `RefNotFound(name)` | `RefNotFoundError` (`KeyError`; `.name`) |
| Ref compare-and-swap failed | `RefConflict { name, expected, actual }` | `RefConflictError` (`ValueError`; `.name`, `.expected`, `.actual`) |
| `push`, `pull` or `clone_to` that is not a fast-forward | `NotFastForward { name, current, new }` | `NotFastForwardError` (`ValueError`; `.name`, `.current`, `.new`) |
| `push` that the check of the server refused | `PushRejected { name, reason }` | `PushRejectedError` (`InvalidValueError`, `ValueError`; `.name`, `.reason`) |
| Call stopped by a [cancellation](#cancellation), by hand or because its time was up | `Cancelled { timed_out }` | `ComputationCancelledError` (`RuntimeError`), `ComputationTimeoutError` (`TimeoutError`), both with `.timed_out` |
| Unknown `policy` / `direction` value | (enums) | `InvalidValueError` (`ValueError`) |
| Algorithm-library measure on a disconnected graph | `NotConnected` | `NotConnectedError` (`InvalidValueError`, `ValueError`) |
| Iteration without convergence, or an exact optimization that needs more than its `max_pivots` | `NoConvergence(iterations)` | `ConvergenceError` (`RuntimeError`; `.iterations`) |
| Integer program that needs more than its `max_nodes` or `max_pivots` | `IntegerProgramUnfinished(so_far)` | `ConvergenceError` (`RuntimeError`; `.iterations`, `.best_objective`, `.best_x`, `.bound`) |
| Community search that needs more than its `max_moves` | `NoConvergence(max_moves)` | `ConvergenceError` (`RuntimeError`; `.iterations`, `.best_communities`) |
| Distance or size overflow | `Overflow` | `LimitExceededError` (`OverflowError`) |
| More than 2³² − 1 distinct IDs in a lineage, or more than 2³² − 2 nodes in one version (the most a snapshot stores) | `CapacityExceeded` | `LimitExceededError` (`OverflowError`) |
| Error from a user algorithm | `Algorithm` | (Rust only) |

`NotFoundError` (`KeyError`) and `InvalidValueError` (`ValueError`) are the common bases of the
not-found and invalid-value classes. Exceptions pickle and keep their details in `args`. The values
in a conflict are exact, also in a pickle: with them a change can be made again elsewhere.

## Threads

- Snapshots, indexes and diffs are immutable and can be shared freely between threads.
- Calls on one `Graph` from several threads are **serialized** by an internal lock: each call is
  atomic, none fails because another is running. (A wait for another call can be
  [stopped](#cancellation), also that of an edit.) Batches are validated and applied under the lock,
  but the input iterable is consumed before it is taken. For parallel edits, give each thread its
  own `branch()` and combine the results with `merge`.
- Long native operations (traversals, index builds and updates, diffs, batch edits, merges,
  serialization, repository file-system work) run with the interpreter detached, after taking
  owned references to their data.
- A `Repository` handle can be shared by threads; several handles and processes can use one
  repository at once (see [Repositories](#repositories)). A `RepositoryServer` serves each
  connection on its own thread, and needs the interpreter only for its `check`.
- On free-threaded CPython (3.14t, 3.15t) the extension runs without the GIL; the guarantees above
  are unchanged and tested under contention.
- The [algorithm library](library.md)'s closeness, harmonic and betweenness centralities (and the
  edge betweenness behind `girvan_newman`), as well as the per-source searches for initial paths,
  pricing and certificate checks in `multicommodity_flow`, run on up to 16 threads for large inputs. The
  environment variable `CHRONOGRAPH_NUM_THREADS` (a positive integer, read once per process; other
  values are ignored) caps them; the default cap is the available parallelism. Sources are split
  into 16 fixed chunks combined in order, so results do not depend on the thread count. Apart from
  them, only `Repository.serve` starts threads, and a request to a remote repository that a
  [cancellation](#cancellation) may stop connects on a thread of its own.

## Cancellation

A call that takes long can be stopped: in Python by Ctrl+C and by
[`cancellation`](python-api.md#stopping-long-calls), in Rust by a token that the call runs under:

```rust
use std::time::Duration;

use chronograph_core::Error;
use chronograph_core::algorithms::betweenness_centrality;
use chronograph_core::cancel::{self, CancelToken};

let token = CancelToken::with_timeout(Duration::from_secs(2));   // or new(), and cancel() elsewhere
match cancel::run(&token, || betweenness_centrality(&snapshot, false, true, false)) {
    Ok(scores) => println!("{} nodes", scores.len()),
    Err(Error::Cancelled { timed_out }) => println!("stopped (time up: {timed_out})"),
    Err(other) => return Err(other),
}
```

`cancel::run` takes any closure and needs no support by the functions that this calls.
`cancel::run_while` asks a function of yours now and then whether to go on (the Python binding looks for
signals in it), and `cancel::shield` protects a part of a closure. Loops of your own, for example in
an [extension](extension.md), call `cancel::poll`.

- **Complete or not at all.** A call either returns what it returns without a cancellation, or an
  error. Versions, indexes and change sets never change, and what a version computes once and keeps
  (the [compressed adjacency](#algorithm-library-cache), the content digest, the index of SPARQL) is
  computed by the next call that needs it if the first one was stopped.
- **A workspace changes as a whole.** Edits (single ones, batches, parallel edges) and commits finish
  once they have begun. In Rust, none begins after the token was cancelled, so a closure that makes
  one after the other stops between two of them; a block in Python does not refuse them, unless they
  have to wait for another thread that uses the same `Graph`: that wait ends like a computation, and
  the edit has not begun. Statements
  compute what they change, so they can be stopped, and are undone then as after an error:
  `execute`, SPARQL updates, `load_into` and `append_into` of RDF, `ontology.integrate` and
  `apply_diff`. In Python, the rows of `execute` become objects before the workspace changes, so that
  a Ctrl+C while they are made leaves it as it was, too. The last look at the tokens and for signals is
  directly before the change. What comes later comes too late: the change is made. Functions that build a new version, such as
  `from_edges`, can be stopped at any time. An iterator that they were reading has lost what they had
  read by then, and nothing more.
- **A repository stays whole.** Operations on a [repository](#repositories) stop between two files
  or in a wait (for a lock, for a server), never in the middle of a file or of moving a ref. The last look
  is directly before a ref moves. One that
  was waiting for a lock when it was cancelled changes nothing, also if the lock is free by the time
  that it notices. A transfer that was stopped leaves commits that no ref reaches, like one whose
  connection broke, and the next one goes on from there; a clone may have moved some refs and others
  not. A garbage collection has deleted some of the commits, the newest first, and the next one
  deletes the rest. A `push` that was waiting for the answer to its last request cannot know whether the
  server moved the ref: ask the remote.
- **How soon.** The loops of the library look at the token several times per millisecond, and a call
  in the main thread of Python looks for signals every 50 milliseconds, and once more before it changes
  something. What cannot be divided comes
  on top: allocating much memory, releasing the Python objects of an unfinished result, and one call
  of a function that you passed. The rows, paths or facts that a stopped computation has collected can
  take as long to release as they took to make, so a thread of its own does that, and their memory is
  free a little later.
- **Threads.** A token holds for the thread that runs under it and for the threads that help this
  one, which have all ended when the call returns. (One that is connecting to a server ends with that
  attempt, and one that releases memory when it is done.) Other threads need a `run` (in Python, a
  block) of their own with the same token.
- **Cost.** A loop that polls reads one variable as long as nothing runs under a token in the whole
  process, and counts to the next look otherwise, as in every call in the main thread of Python. That
  makes the functions of the library 2 to 3 % slower on average
  ([measurements](performance.md#cancellation-05)).
- **Not in WebAssembly.** The stack is unwound to end a call, and WebAssembly modules cannot do that:
  there `cancel::run` only looks at the token before the call. Terminate the Web Worker instead
  ([limits](wasm.md#limits)).

## Algorithm library cache

The [algorithm library](library.md) runs on a compressed adjacency view of a snapshot: node `i` is
the `i`-th ID in UTF-8 byte order and every neighbor list is sorted the same way, which is what
makes its tie-breaking deterministic. The view is built on the first library call on a snapshot
(`O(n log n + m)` time; 12 bytes per adjacency entry, of which an undirected edge and a directed arc
each have two, 28 per node of an undirected and 36 of a directed graph on a 64-bit machine, and the
index described below), stored in the snapshot and shared
by every later call and thread; it is never rebuilt, because a snapshot never changes, and it is
freed with the snapshot. `copy.copy` and `copy.deepcopy` of a snapshot share it; a new version
(even `branch().commit()` without edits) and a deserialized snapshot build their own, and
serialization never stores it.

On that same snapshot, a `limit` on simple paths, shortest paths, maximal cliques or
topological orders returns a prefix of the unlimited answer. Selecting `sources` for
all-pairs searches restricts only the rows, not the graph searched. A community move
budget changes neither the moves nor their order: the search returns the same partition
or reports non-convergence. See the [algorithm library](library.md) for the bounds.

Building the view needs two things per node: its place in ID order and, for the adjacency, its
index by handle (the number that stands for an ID in the lineage). Both follow the version, not
the lineage. The order comes from a table of ID ranks that the lineage caches (4 bytes per
handle), extended to the version's largest handle by sorting the missing ones only; a version of
which fewer than a quarter of the handles up to there are nodes, such as a small branch after
another branch brought in many IDs, sorts its own nodes instead. The index is an array over the
same handles (4 bytes each) while that is at most 16 slots per node and edge, and a sorted list with
binary search beyond (8 bytes per node), so building a view takes `O((n + m) log n)` time whatever
other branches did. The index stays with the view, because queries look nodes up in it: 4 bytes per
node if every handle is a node, and at most `64(n + m)` bytes.

## Exact linear programs

`linear_program` and `multicommodity_flow` ([linear programs](linear-programming.md)) compute in
exact rational arithmetic and return rationals (Python `Fraction`s, `"p/q"` strings in
WebAssembly). Each answer (optimal, infeasible or unbounded) comes with a certificate that has
been checked in exact arithmetic before it is returned; a floating-point simplex only proposes
the basis that the exact computation starts from, so it can change which of several optimal
solutions is returned, never the status or the optimal value. The same holds for the basis that
`LinearProgram.solve` and `linear_program` may be given to start from
([scenarios](linear-programming.md#scenarios)): it is a hint, whatever program it is from, and the
certificate is checked against the program at hand. The `start` of `multicommodity_flow`
([an earlier result](linear-programming.md#a-flow-from-an-earlier-result)) is such a hint, too. `verify` of a result repeats the check, also for a
changed program or [another version](linear-programming.md#is-the-plan-still-optimal) of the graph.
`max_pivots` limits the work; a call that needs more raises a `ConvergenceError`.

With `integers`, the answer is the optimum among the points where these variables are integers
([integer programs](linear-programming.md#integer-programs)), never one within a tolerance. Its certificate is a
tree of branches whose leaves cover all of these points, each with multipliers that prove that it is empty
or not better than the answer; `verify` checks it without the solver. The order of the search is fixed, so its
counts are the same everywhere.
If `max_nodes` or `max_pivots` ends it, the `ConvergenceError` has the best point so far and the proved bound.

Edge weights are read exactly as capacities, and results are deterministic. Like the rest of the library, both compute on one
snapshot; there is no incremental index for them.

## Memory retention

- A snapshot keeps its graph state (shared with other versions), the chain of commit deltas and
  messages back to the root, and the lineage symbol table alive — but not the materialized graphs of
  its ancestors. A merge commit also keeps the metadata of the version it merged (its deltas, not
  its graph), so a snapshot keeps the delta chains of every version merged into its history.
- A version shares all graph storage its commits did not change with its parent. An edited node
  costs a copied path of the node trie (a leaf of 8 node entries and the branches above it) and
  its rewritten adjacency: the whole list up to 64 neighbors, otherwise only the blocks of at most
  64 entries the edit touched and the list of blocks ([decision 63](decisions.md)).
- A version's own storage follows its live nodes, edges and attributes: removing them frees the
  storage pages they leave empty, which earlier versions keep only while they are alive.
- An index keeps its snapshot, and a validator of [entailments](shacl.md#validating-what-an-ontology-entails)
  its reasoner. A workspace keeps its parent version's metadata. Of attribute values,
  a [Datalog](datalog.md#costs-and-limits) index (or a reasoner) keeps those of its version's
  facts, not those that the versions before it had.
- IDs introduced by dropped branches stay in the lineage symbol table until every object of the
  lineage is gone. An edit that fails leaves no ID behind: single edits and batches are checked
  before they intern anything, and an all-or-nothing operation of several steps (a SPARQL Update
  request, a Cypher statement, loading a document, `amend`, a
  `publish` that replays commits) takes the IDs of its first steps back when a later one fails, except
  those that another branch interned meanwhile. If a `publish` is refused after its replay (by its
  `check`, or because another writer was faster), the new IDs go with the last object that holds the
  refused version.
- Dropping the last handle frees everything; long histories are released iteratively (no deep
  recursion). The library never compacts a history by itself: it grows until
  [`without_history`](#endless-histories-without_history) starts a new one.

## Limits

- At most 2³² − 1 distinct node IDs per lineage and 2³² − 2 nodes per version (the most the
  [snapshot format](format.md) stores, so every version can be serialized and read back);
  distances below 2⁹⁶ (always true for valid inputs).
- At most 2³¹ variables, 2³¹ constraints and 2³² − 1 nonzero coefficients in an exact linear program,
  also in the one that a multicommodity flow generates, whose variables are its paths, and at most
  2³² − 1 arcs in its network ([details](linear-programming.md#errors)).
- Version IDs are process-local; commit IDs (`Snapshot.commit_id`) are stable everywhere. Live
  objects are not shared between processes; processes share histories through a
  [repository](#repositories).
