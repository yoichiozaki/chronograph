# Semantics

This document is the behavioural contract of Chronograph 0.1. The Rust crate
(`chronograph-core`) and the Python package (`chronograph`) implement the same semantics; the
Python column of the error table shows the exception raised for each core error.

## Identifiers

- Node IDs are nonempty strings (Python `str`, Rust UTF-8 `&str`). They are compared exactly,
  byte for byte: no Unicode normalization, case folding or locale rules (`"e\u0301"` and `"é"`
  are different nodes). Every sorted list is in UTF-8 byte order.
- The empty string is not a valid ID (`add_node("")` raises `ValueError`); lookups of `""` behave
  like any unknown ID (membership tests return `False`, lookups raise `KeyError`).
- Nodes are never created implicitly: `add_edge` on a missing endpoint raises `KeyError`.
- Internally every lineage interns IDs to dense handles. A handle always denotes the same ID in
  every version of the lineage (siblings included) and is never reused, so comparisons between
  versions are comparisons of external IDs. Handles are not exposed.

## Graphs, workspaces and snapshots

- `Graph(directed=True)` creates a **workspace** that starts a new **lineage**. Directedness is
  fixed for the lineage.
- Directed graphs: `(u, v)` and `(v, u)` are different edges. Undirected graphs: the unordered pair
  is one logical edge, reachable from either endpoint; output lists it once with `u <= v`.
- Self-loops are allowed and count as one edge (`edge_count`, `edges()` and `neighbors()` list them
  once). Parallel edges are not supported (adding an existing edge raises `ValueError`).
- Weights are exact integers in `0..=2**64-1`. Distances are exact (computed with checked 128-bit
  arithmetic and returned as Python `int`); unreachable is `None`, never a sentinel number.
- Mutators: `add_node`, `remove_node` (also removes every incident edge), `add_edge(u, v, weight=1)`,
  `remove_edge`, `set_weight`, and the atomic batches `add_nodes(iterable)` and
  `add_edges(iterable_of_triples)`. They return `None`.
- **Atomicity.** Every failing call leaves the workspace and its pending change set exactly as
  before. Batches are validated completely (including duplicates inside the batch, in either
  orientation for undirected graphs) before any change is applied. In Python the iterable is
  consumed first, so an exception raised by a generator midway also leaves the graph unchanged.
- Re-adding a removed node creates an isolated node; removed edges are never resurrected.
- `commit(message="")` freezes the workspace into an immutable **snapshot**, makes it the
  workspace's parent and returns it. Every commit, including an empty one, gets a new version ID.
- `Snapshot.branch()` returns a new independent workspace starting at exactly that version. It is
  `O(1)` and shares all storage with the snapshot. Edits never leak into the parent or siblings.
- Only snapshots are algorithm inputs; passing a `Graph` where a `Snapshot` is required raises
  `TypeError` (Python) or does not compile (Rust).
- A snapshot stays fully readable after the workspace and every other Python or Rust handle are
  dropped. Snapshots and indexes are immutable and thread-safe (`Send + Sync`).

### Snapshot API

| Member | Meaning |
|---|---|
| `version_id` | Opaque string, unique within the lineage and within the process while the lineage lives. Derived from a process-local lineage counter and a per-lineage commit sequence, never from wall-clock time; not stable across processes; not persisted anywhere. |
| `parent_id` | Version ID of the parent, `None` for the root. |
| `message`, `directed`, `node_count`, `edge_count`, `depth` | As named; `depth` counts commits from the root. |
| `has_node(id)`, `has_edge(u, v)` | `False` for unknown IDs. |
| `weight(u, v)` | `KeyError` if a node or the edge is missing. |
| `nodes()`, `edges()` | Sorted lists (`edges()` sorted by `(u, v)`). |
| `neighbors(u)`, `predecessors(u)` | Outgoing / incoming `(id, weight)` pairs sorted by ID (both are incident edges for undirected graphs). |

## Lineage and version history

- A commit has exactly one parent (or none for the root) and any number of children. There is no
  merge. Commit order is discrete version history, **not** real-world event time.
- Each commit stores its **normalized delta** relative to its parent: for each touched node or
  edge, the state before the first edit and after the last edit of that commit. Net-zero edits
  (for example adding and removing the same edge, or setting a weight back) disappear.
- Two snapshots are in the same lineage if they descend from the same root. Operations across
  lineages raise `ValueError`.

## Structural diff

`cg.diff(old, new)` works for any two snapshots of one lineage: ancestor → descendant, the
reverse, siblings and distant cousins. It reports the **net** difference:

- `added_nodes`, `removed_nodes`: final membership only (removing and restoring an ID is no change).
- `added_edges`, `removed_edges`: `(u, v, weight)` triples. Removing a node reports each incident
  edge once (no double counting).
- `weight_changes`: `(u, v, old, new)` for edges present on both sides with different weights.
- Lists are sorted by ID; undirected edges are reported with `u <= v`. `diff(a, a)` is empty and
  `diff(b, a)` is the inverse of `diff(a, b)`.

It is computed from the deltas on the two paths from the lowest common ancestor, never by
scanning graphs; see [algorithms](algorithms.md#structural-diff) for the cost.

## Traversals and shortest paths

Determinism policy shared by every algorithm:

1. Neighbors are visited in ID order (UTF-8 bytes).
2. Priority-queue ties on equal distance are broken by ID.
3. A distance label changes only on strict improvement.

Consequently static results (BFS/DFS orders, distances and witness paths) do not depend on the
order in which nodes and edges were inserted.

- `cg.bfs(snapshot, source)`: reachable IDs in visit order, source first; nodes are marked when
  enqueued.
- `cg.dfs(snapshot, source)`: preorder identical to a recursive DFS visiting neighbors in ID order,
  implemented with an explicit stack (no recursion, safe on 100,000-vertex chains).
- `cg.shortest_path(snapshot, source, target)`: one minimum-cost path as a list, `[source]` if
  `source == target`, `None` if `target` exists but is unreachable; `KeyError` for unknown IDs.
- `cg.sssp(snapshot, source)` returns an immutable `Paths` index (mode `"build"`):
  `distance_to(node)` (exact `int` or `None`), `path_to(node)` (one witness or `None`), `source`,
  `version_id`, `snapshot`, `mode`, `stats`, `at(target)` and `diff(other)`. Unknown nodes raise
  `KeyError`.
- Witnesses are simple paths whose edges exist with exactly the reported total cost.
  Predecessor chains never contain cycles, even with zero-weight cycles in the graph.

### Advancing an index: `at(target)`

`target` must be the same version or a strict descendant in the same lineage.

| Target | Result |
|---|---|
| same version | the same index (may be the same object), mode unchanged |
| descendant, every commit on the path only adds nodes, inserts edges or keeps/lowers weights (empty commits included) | `mode == "incremental"` |
| descendant, some commit on the path removes a node or an edge or raises a weight | `mode == "rebuild"` with `stats["reason"]` naming the first such change |
| ancestor, sibling, other lineage | `ValueError`; the index is unchanged |
| descendant without the source node (SSSP) | `ValueError` |

Eligibility is checked per commit on the path, conservatively: a weight raised in one commit and
lowered back in the next still forces a rebuild. Net-zero edits inside one commit disappear and do
not force rebuilds. Repeated `at` calls from the same index are independent. An incremental result
may keep a different equal-cost witness than a fresh build; distances are always equal, and the
same schedule always yields the same witnesses.

### `Paths.diff(other)`

Requires the same source and lineage (siblings are fine; `ValueError` otherwise). Returns
`{node: (old, new)}` sorted by ID for nodes present in both versions whose distance differs;
`None` means unreachable. Witness-only changes are ignored. Use `cg.diff` for added or removed
nodes.

### Stats

`stats` returns a new dict on every access (mutating it does not affect the index). Counters
describe only the operation that produced that index version.

| Key | Meaning |
|---|---|
| `mode`, `reason` | How the index was produced; the rebuild reason or `None`. |
| `version_steps` | Commits between the previous index version and this one (0 for a build). |
| `changed_edges` | Distinct logical edges changed on those commits (any kind). |
| `scanned_edges` | Adjacency entries examined while relaxing settled vertices (or BFS for connectivity builds). |
| `successful_relaxations` | Strict label improvements. |
| `changed_labels` | Distinct nodes whose label was written. |
| `seed_checks` | Changed arcs examined as incremental seeds. |
| `heap_pushes`, `heap_pops` | Priority-queue operations (pops include stale entries). |
| `copied_blocks` | Shared label-trie nodes copied by path copying (incremental updates only). |
| `added_nodes`, `unions`, `find_steps` | Connectivity only: singleton components added, successful unions, parent links followed. |

Counters are exact (they are asserted on tiny graphs in `tests/incremental_sssp.rs`); allocation
counts are not reported because they are not measured by the library.

## Connectivity

`cg.connectivity(snapshot)` accepts only undirected snapshots (`ValueError` for directed ones,
instead of guessing weak or strong connectivity). The `Components` index offers `connected(u, v)`
(a node is connected to itself; `KeyError` for unknown IDs), `component_count` (isolated nodes
count), `at(target)` with the same rules as `Paths.at` (weights never matter; any node or edge
removal triggers a rebuild), `mode`, `stats`, `version_id` and `snapshot`.

## Errors

| Situation | Rust `Error` | Python |
|---|---|---|
| Empty ID on `add_node` | `EmptyNodeId` | `ValueError` |
| Non-`str` ID, `bool` or non-`int` weight | (type system) | `TypeError` |
| Negative weight | (type system: `u64`) | `ValueError` |
| Weight above `2**64 - 1` | (type system) | `OverflowError` |
| Existing node / edge | `NodeExists`, `EdgeExists` | `ValueError` |
| Duplicate inside a batch | `DuplicateNode`, `DuplicateEdge` | `ValueError` |
| Missing node / edge | `NodeNotFound`, `EdgeNotFound` | `KeyError(id)` / `KeyError((u, v))` |
| Unrelated lineages | `UnrelatedLineage` | `ValueError` |
| `at` to an ancestor or sibling | `NotDescendant` | `ValueError` |
| `at` to a version without the source | `SourceMissing` | `ValueError` |
| `Paths.diff` with another source | `SourceMismatch` | `ValueError` |
| Connectivity on a directed graph | `RequiresUndirected` | `ValueError` |
| Distance or size overflow | `Overflow` | `OverflowError` |
| More than 2³² − 1 distinct IDs in a lineage | `CapacityExceeded` | `OverflowError` |
| Error from a user algorithm | `Algorithm` | (Rust only) |

Errors cross the FFI boundary as exceptions. Weight validation happens on the Python object before
any numeric conversion.

## Threads and the GIL

Snapshots, indexes and diffs are immutable and can be shared freely between threads. A `Graph`
workspace is mutable: in Python, concurrent mutation of one `Graph` from several threads raises
`RuntimeError` ("already borrowed") instead of racing. Long native operations (traversals, index
builds and updates, diffs, bulk edge insertion) release the GIL after taking owned references to
the data they need.

## Memory retention

- A snapshot keeps its graph state (shared with other versions), the chain of commit deltas and
  messages back to the root, and the lineage symbol table alive — but not the materialized graphs of
  its ancestors.
- An index keeps its snapshot. A workspace keeps its parent version's metadata.
- IDs introduced by dropped branches stay in the lineage symbol table until every object of the
  lineage is gone.
- Dropping the last handle frees everything; long histories are released iteratively (no deep
  recursion). There is no history compaction in 0.1.

## Limits

- At most 2³² − 1 distinct node IDs per lineage; distances below 2⁹⁶ (always true for valid inputs).
- No durable storage, no persistence of version IDs, no multi-process sharing.
