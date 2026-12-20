# Algorithms, correctness and complexity

Notation: `n` nodes and `m` logical edges in the version at hand, `N` the lineage's handle bound
(distinct IDs ever interned; `N ≥ n`), `d(x)` the degree of `x`, `W = 32` the trie fanout and
`h = ⌈log_32 N⌉` the trie height. Costs exclude converting results to Python objects.

## Storage

Every version's graph is a **persistent radix trie** (fanout 32, path copying) mapping node
handles to a node entry that holds two independently shared adjacency **buckets** (`out` and, for
directed graphs, `inc`). Buckets are immutable arrays of `(neighbor, weight)` packed in 12 bytes
and sorted by the neighbor's ID, so traversals see neighbors in ID order without sorting.

- **Branch** clones the trie root: `O(1)`, no vertex or edge is enumerated (asserted by root
  pointer identity in `branching_and_unchanged_commits_share_the_whole_trie`).
- **Edit** copies the trie path to each touched node entry (≤ `h + 1` trie nodes: a 1 KiB leaf and
  256-byte branches) and rebuilds each touched bucket (`O(d)`). All other node entries and buckets
  remain shared with every version that references them (asserted with pointer identity on a
  20,000-node graph: ≤ 2 leaves and exactly 2 buckets unshared after one reweight). A workspace
  that edits the same path repeatedly before committing mutates in place (`Arc::make_mut`).
- Incoming buckets make `remove_node` `O(Σ incident (h + d(neighbor)))` without scanning the
  graph; both buckets of an edge are updated in the same call (validation happens first, so the
  update cannot stop halfway).
- **Bulk insertion** (`add_edges`) validates the whole batch, ranks the neighbor IDs once, sorts
  the new entries with integer keys and merges each touched bucket once:
  `O(k log k + Σ touched bucket sizes)` for `k` edges.
- **Pending changes** are a hash map of first-before / last-after values per key; **commit**
  normalizes them into a sorted delta (`O(p log p)` for `p` touched keys) and freezes the trie in
  `O(1)`.
- **Version metadata** (`VersionMeta`) holds the parent link, depth, message and delta. It never
  references a graph state, so descendants keep the delta chain alive but not ancestor graphs.
  `Drop` unlinks uniquely owned ancestors in a loop (a 1,000,000-commit chain is dropped on a
  256 KiB stack in `tests/stress.rs`).
- **IDs** are interned per lineage in an append-only table (copy-on-write chunk directory, lock-free
  reads for algorithms).

| Operation | Cost |
|---|---|
| node lookup by ID | hash of the ID + `O(h)` trie walk |
| adjacency iteration of `x` | `O(h + d(x))`, in ID order |
| `has_edge` / `weight` | `O(h + log d · |id|)` (binary search with byte comparisons) |
| `add_edge` / `remove_edge` / `set_weight` | `O(h + d(u) + d(v))` plus `O(log d)` comparisons |
| `remove_node(x)` | `O(Σ over incident edges (h + d(neighbor)))` |
| `add_edges` (`k` edges) | `O(k log k + Σ touched bucket sizes + touched nodes · h)` |
| `commit` | `O(p log p)` for `p` pending keys |
| `branch` | `O(1)` |
| ancestry check / delta path | `O(depth difference)` |
| `nodes()` / `edges()` | `O(n log n)` / `O(n log n + m)` (sorted output) |
| drop | `O(uniquely owned trie nodes, buckets and deltas)`, iterative |

## Structural diff

`diff(a, b)` walks both metadata chains up to the lowest common ancestor (`O(depth(a) + depth(b) −
2 depth(lca))`), composes the commit deltas of each side into first-before / last-after maps and
compares the final values per key: `O(P + K log K)` where `P` is the number of delta entries on
both paths and `K` the number of reported changes (sorting). No graph is scanned, so the cost is
independent of graph size. A very long history that rewrites the same keys many times makes `P`
larger than the net result; there is no compaction in 0.1.

## Traversals

- BFS marks on enqueue; DFS uses explicit `(vertex, next neighbor index)` frames, which reproduces
  the preorder of a recursive DFS that visits neighbors in ID order. Both are `O(N + n h + m)` time
  (dense visited array plus trie walks).

## Dijkstra (builds)

Binary heap keyed by `(distance, ID)` with stale-entry rejection; labels change only on strict
improvement and additions are checked (a sum that would not fit is an error, not a wrapped value).
`O(m log n)` heap work plus `O(n h + N)` for trie walks and dense label arrays, followed by an
`O(N)` bottom-up construction of the persistent label trie.

Two implementation details keep the heap cheap without changing any result:

- **Tie order through ranks.** The lineage caches the position of every interned ID in UTF-8 byte
  order (`O(n log n)` to compute; one `u32` per ID). Interning only appends, so the relative order
  of existing IDs never changes and one table serves every version whose handles it covers,
  including sibling branches. Builds compute the table when it is missing or too short; an
  incremental update only uses a table that already covers its target and otherwise compares the
  ID strings. Both orders are the same total order, so the pop sequence — and therefore every
  label and witness — is identical (asserted by internal tests that run both).
- **Distance width.** Each version keeps `weight_bound`, the largest weight ever written on its
  history. If `bound × weight_bound ≤ 2⁶⁴ − 1` (`bound` = one past the largest handle), no
  tentative distance can exceed `u64` (at most `bound − 1` settled edges plus one), so the heap uses
  `u64` keys; otherwise `u128`. Both bounds only grow along history, so the labels of any ancestor
  index fit as well. Labels always store the exact value.

On a 50,000-vertex / 300,000-arc graph this halves the time of a fresh build compared with
`(u128, &str)` heap keys (measured during development: about 31–34 ms → 13–17 ms, identical
labels); see the before/after section of [performance](performance.md).

**No predecessor cycles.** In a build, a vertex's final predecessor was settled before the vertex
itself, so predecessor chains strictly decrease in settle order. Zero-weight cycles cannot create
a cycle because a label is only replaced by a strictly smaller distance.

## Incremental shortest paths

For a target reached only through commits that add nodes, insert edges or keep/lower weights:

1. Share the parent's label trie (new vertices are implicitly unreachable).
2. Collect the changed arcs of all commits on the path; take each arc's final weight; deduplicate
   in key order; expand undirected edges into both orientations.
3. Seed: for each changed arc `u → v` with a finite `d(u)`, if `d(u) + w < d(v)` set
   `d(v) = d(u) + w`, `pred(v) = u` and push `v`.
4. Run Dijkstra from the seeds: pop the smallest `(distance, ID)`, skip stale entries, and relax
   **every** outgoing arc of the popped vertex in the target version (so a newly reached vertex
   propagates through other new arcs even if their own seed check failed).
5. Stop when the queue is empty. Labels that did not improve keep their predecessor.

**Correctness.** Every old path still exists in the target with no larger cost, so old distances
are upper bounds. Suppose a vertex ends with a label larger than its true distance and consider a
shortest target path to it; let `z` be the first vertex on that path whose label is too large and
`q` its predecessor on the path (whose label is correct). If `q` improved during the run, it was
popped with its final distance before `z` could be popped and relaxed `q → z`, fixing `z`. If `q`
did not improve, its label is its old exact distance; if `q → z` is unchanged, the old triangle
inequality already bounds `z`'s label; if it is a changed arc, it was seeded with the final weight.
Each case contradicts the assumption. Unchanged vertices keep their old predecessor, whose label is
also unchanged (an improved predecessor would have strictly improved them); every improved vertex
has a predecessor that was either unchanged or settled earlier, so predecessor chains remain
acyclic, including with zero-cost cycles.

**Cost.** `O(c log c + (S + L) log Q + L h)` where `c` is the number of changed arcs, `S` the
`scanned_edges`, `L` the `changed_labels`, `Q` the heap size and `h` the label-trie height
(each changed label path-copies at most `h + 1` trie nodes; `copied_blocks` counts the copies).
Insertions entirely inside an unreachable region cost `O(c log c)` and scan nothing (asserted on a
12,000-node graph). The worst case is a change that improves most of the graph: then the update
does the work of a full Dijkstra **plus** persistence overhead and can be slower than a fresh build
(see the adverse cases in [performance](performance.md)).

**Unsupported changes.** Removing a node or an edge or raising a weight on any commit of the path
triggers a full rebuild on the target (mode `rebuild`, with a reason). This is deliberately
conservative: a raise followed by a lowering in a later commit still rebuilds.

**Distance diff.** `Paths.diff` walks both label tries and skips subtrees shared by pointer, so its
cost is proportional to the unshared label-trie nodes (32 labels each) plus sorting the output; for
an index produced by a rebuild nothing is shared and the walk is `O(N)`.

## Connectivity

A persistent disjoint-set forest stored in a persistent trie: union by size, **no path
compression** (queries never mutate shared state). Builds label components by BFS so every initial
tree has depth one (`O(N + n h + m)`). Union by size bounds every find by `⌊log₂ n⌋` parent links,
each a trie read of `O(h)`, so `connected` costs `O(h log n)`; a union path-copies two trie paths.
Incremental updates add new nodes as singletons and union inserted edges (weights never matter);
self-loops and redundant unions change nothing. Any node or edge removal triggers a rebuild — a
deletion can split a component, which a union-find cannot undo. No inverse-Ackermann bound is
claimed because path compression is not used.

## Determinism

All algorithms iterate buckets in ID order and break queue ties by ID, so results depend only on
the logical content of the version (and, for incremental updates, on the sequence of versions the
index went through). `tests/static_algorithms.rs` rebuilds the same graph with six shuffled
insertion orders and checks identical BFS/DFS orders and witnesses.
