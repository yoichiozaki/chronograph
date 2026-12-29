# Algorithms, correctness and complexity

Notation: `n` nodes and `m` logical edges in the version at hand, `N` the lineage's handle bound
(distinct IDs ever interned; `N ≥ n`), `bound` one past the largest handle the version's history
stored (`n ≤ bound ≤ N`), `d(x)` the degree of `x`, `W = 32` the trie fanout and `h = ⌈log_32 N⌉`
the trie height (within one level for the node trie, whose leaves hold 8 entries). Costs exclude
converting results to Python objects. A term `bound` or `N` is for arrays with a slot for each handle:
it is about `n`, unless the version has only a small part of the nodes that its lineage has seen before.

**Scratch arrays.** Algorithms that run on the persistent adjacency keep a value for each node while they
run (a mark, a label, a number). Such an array has a slot for each handle below `bound` while that is at
most `16 (n + m)`. Beyond, it has `n` slots, and a handle is found by binary search in the sorted handles of
the version: the adjacency entries then cost `O(m log n)` instead of `O(m)`. A search that may reach only a
part of the nodes (maximum flows, dominator indexes, the constants of a Datalog program) takes a hash table
instead. So a small branch in a lineage with many names costs what its own nodes and edges cost. Results,
ties and statistics are the same either way. The costs below are those of the arrays by handle, without
a term for their slots.

Other libraries have algorithms that follow changes as well. Which ones, and what differs, is
[on the page about other tools](alternatives.md#a-stream-of-changes).

## Storage

Every version's graph is a **persistent radix trie** (branches of 32 children, leaves of 8 node
entries, path copying) mapping node handles to a node entry that holds two independently shared
adjacency **buckets** (`out` and, for directed graphs, `inc`). A bucket holds `(neighbor, weight)`
entries packed in 12 bytes and sorted by the neighbor's ID, so traversals see neighbors in ID
order without sorting: up to 64 entries in one immutable array, longer buckets as a list of
immutable **blocks** of 16 to 64 entries ([decision 63](decisions.md)).

- **Branch** clones the trie root: `O(1)`, no vertex or edge is enumerated (asserted by root
  pointer identity in `branching_and_unchanged_commits_share_the_whole_trie`).
- **Edit** copies the trie path to each touched node entry (≤ `h + 1` trie nodes: a 272-byte leaf
  and 280-byte branches) and rebuilds each touched bucket: an array of up to 64 entries whole, a
  longer bucket by copying the block the change falls into (split when it would exceed 64
  entries, merged with a neighbor below 16) and the block list, `O(64 + d / 64)` entries. All
  other node entries, buckets and blocks remain shared with every version that references them
  (asserted with pointer identity on a 20,000-node graph: ≤ 2 leaves and exactly 2 buckets
  unshared after one reweight; at a hub of 1,000 neighbors, all blocks but one). A workspace
  that edits the same path repeatedly before committing mutates in place (`Arc::make_mut`).
- Incoming buckets make `remove_node` `O(Σ incident (h + c(neighbor)))` without scanning the
  graph, where `c(x)` is the cost of rewriting one entry of `x`'s bucket: `d(x)` up to 64 entries,
  `O(64 + d(x) / 64)` beyond; both buckets of an edge are updated in the same call (validation happens first, so the
  update cannot stop halfway).
- **Bulk insertion** (`add_edges`) resolves all endpoints under one read lock of the symbol table,
  finds the first duplicate in input order with a stable LSD radix sort of the edge keys, skips the
  existing-edge lookups when the version has no edges yet, orders neighbors by the cached ID ranks
  (extended to the version's handles when the batch has at least a quarter as many edges), groups
  the new entries by bucket — with a counting sort when the batch has at least a quarter as many
  entries as the handle bound, otherwise with a comparison sort — and merges each touched bucket
  once, finding each new entry by an exponential search from the previous one and rewriting only the
  touched blocks of a chunked bucket: `O(k log k + Σ touched bucket sizes)` for `k` edges, `O(k +
  bound + Σ touched bucket sizes)` plus per-bucket sorts for large batches. `add_nodes` into an
  empty version builds the node trie bottom-up in one pass.
- **A version that comes as a whole** (`Snapshot.from_bytes`, `rdf.parse`, `rdf.load_into` for a
  workspace without nodes) is written from the leaves up, in one pass over its nodes, edges and
  attributes in ID order: `O(n + m)`, without a lookup, search or sort per edge. A new lineage gives
  the nodes their handles in that order, so its table of ID ranks is known from the start. Where other
  branches have interned the IDs in another order, the nodes and the edges with attributes are sorted
  by their handles in addition. The tries
  and buckets are those that the edits would have made. Equal attribute maps of the source become
  one allocation, as far as that shows without a search: per predicate in RDF, among the last
  maps read in a file, per key and weight in `add_parallel_edges`. A document for a workspace that
  has nodes is compared with it in one walk along both, in ID order.
- **Batch removals and reweights** (`remove_nodes`, `remove_edges`, `set_weights`) validate the
  whole batch first (lookups, existence, duplicates by radix sort, first error in input order),
  then collect the changes of every bucket, each edge once also when both its ends are removed, and
  rewrite each touched adjacency and attribute bucket once. A weight that an edge has already
  touches no bucket. Neighbors are put in order only where
  a bucket has several changes. Undoing a commit, for time travel, takes the same path.
- **Batches of parallel edges** (`add_parallel_edges`) validate the edges in input order against a
  plan per connected pair: the records the pair has, those added so far, their smallest weight
  and where to go on looking for an unused automatic key. Applying it writes each pair's record
  map once, the attribute bucket of each owner once and the adjacency entries of the pairs that
  are new or whose smallest weight falls. The minimum is that of the projected edge and the new
  weights, so no stored record is decoded.
- **Pending changes** are a hash map of first-before / last-after values per key; **commit**
  normalizes them into a sorted delta (`O(p log p)` for `p` touched keys) and freezes the trie in
  `O(1)`.
- **Version metadata** (`VersionMeta`) holds the parent link, depth, message and delta, and for a
  merge commit a link to the version it merged. It never references a graph state, so
  descendants keep the delta chain alive (and the chains of merged versions) but not ancestor
  graphs. `Drop` unlinks uniquely owned ancestors and merged versions in a loop (a
  1,000,000-commit chain is dropped on a 256 KiB stack in `tests/stress.rs`, and so is a chain of
  merges in which every merge commit is owned only by the next one's record).
- **IDs** are interned per lineage in a table that every branch shares (copy-on-write chunk
  directory, lock-free reads for algorithms). An operation of several steps that may still fail
  holds claims on the IDs it interned. Success settles them; failure removes those that nobody
  else claims or has interned for good, `O(k log k)` for `k` IDs, and their handles go to the next
  new IDs. Other branches never wait for the operation or notice it.

| Operation | Cost |
|---|---|
| node lookup by ID | hash of the ID + `O(h)` trie walk |
| adjacency iteration of `x` | `O(h + d(x))`, in ID order |
| `has_edge` / `weight` | `O(h + b log d)` for an ID of `b` bytes (binary search, over the blocks first, with byte comparisons) |
| `add_edge` / `remove_edge` / `set_weight` | `O(h + c(u) + c(v))` plus `O(log d)` comparisons |
| `remove_node(x)` | `O(Σ over incident edges (h + c(neighbor)))` |
| `add_edges` (`k` edges) | `O(k log k + Σ touched bucket sizes + touched nodes · h)` |
| `remove_edges` / `set_weights` (`k` edges), `remove_nodes` (`k` incident edges) | `O(k log k + Σ touched bucket sizes + touched nodes · h)` |
| `add_parallel_edges` (`k` edges) | `O(k log k + records of the touched pairs + Σ touched bucket sizes)` |
| `apply_diff` (`K` entries) | `O(K)` validation lookups + incident scans of removed nodes + the batch costs above |
| `commit` | `O(p log p)` for `p` pending keys |
| `branch` | `O(1)` |
| ancestry check | `O(depth difference)` |
| delta path | `O(commits on the path)` time and space: the depth difference, or up to the depth of the target if the path crosses a `without_history` cut |
| `nodes()` / `edges()` | `O(n log n)` / `O(n log n + m)` (sorted output) |
| drop | `O(uniquely owned trie nodes, buckets, blocks and deltas)`, iterative |

## Structural diff

`diff(a, b)` walks both metadata chains up to the lowest common ancestor (`O(depth(a) + depth(b) − 2
depth(lca))`): a version is always newer than its ancestors, so the walk continues from the newer of
the two versions it has reached until they are the same. It then composes the commit deltas of each
side into first-before / last-after maps and compares the final values per key: `O(P + K log K)`
where `P` is the number of delta entries on both paths and `K` the number of reported changes
(sorting). No graph is scanned, so the cost is independent of graph size. A very long history that
rewrites the same keys many times makes `P` larger than the net result. Two versions whose histories
`without_history` separated have no such paths. The walk ends at the newer of the two roots, so the
history that was cut off is not searched. If that root took over the content of the other version,
the commits after it are the difference; otherwise the contents are compared in `O(n log n + m)`.

`diff_since_common_ancestor(ours, theirs)` composes only the `theirs` side of the same walk:
`O(P_theirs + K log K)`.

## Change sets and merges

`apply_diff` evaluates the three-way rule per entry with hash lookups in the working state
(`O(h + log d)` each), checks the incident edges of every node the change removes (`O(d)` per
node) and only then applies the batches (`add_nodes`, `remove_edges`, `set_weights`, `add_edges`,
`remove_nodes`) inside a transaction that restores the working state and pending change set if
anything fails (nothing can fail after validation; the transaction makes the all-or-nothing
guarantee independent of that argument). `merge` finds the change set (below), and then it is
`apply_diff` + `commit` on a branch of `ours`.

If [nodes are implied by their edges](semantics.md#nodes-implied-by-their-edges), the entries for nodes
are not compared. After the rule has decided about edges and attributes, the ends of what it adds are the
nodes that come, and a node goes if the edges and attributes that the change takes are as many as it
has. These numbers are known without a look at its other edges, so the change alone counts
(`O(h + log d)` per entry), also at a node with many edges.

**What a merge starts from** ([semantics](semantics.md#changes-and-merges)). As long as neither side
has merged anything since their lowest common ancestor, that is the base, and the change set is
`diff_since_common_ancestor(ours, theirs)` at its cost. Otherwise both histories are walked back
together, along parents and merged versions. Every version has a place after all that it contains,
so a heap gives the versions latest first, and when one is visited it is known which sides contain
it. A version that both contain, reached from no other such version, is a best common ancestor. The
walk ends when one side has nothing left that the other one does not contain: `O(r log w)` for `r`
versions visited and a frontier of `w` of them. All of them are later than the best common
ancestors, however long the history before is. For that, a place is never much later than those of
the versions contained: a merge comes right after its two versions, and a commit that a repository
loads next to known ones right after its parent, not after a branch that was loaded long before. A
side that is a plain line of commits from an old version is recognized along the parents alone,
which takes a fraction of the time (many branches of one version, merged one after another).

If the base is an ancestor of `theirs`, the commits after it are composed as in a diff. Otherwise
(`theirs` has got the base through a merge, or there are several) each element is decided by itself:

- **A merge has no change of its own.** If none of the commits that `v` has beyond `c`, which it
  contains, has changed an element, `v` has the value of `c`. Going back from `v` to `c`, a commit
  that does not change the element has the value of its parent. A merge has the value of its side
  that contains `c`: if the other side had another value and won, a commit that it alone contains
  would have changed the element, and `c` does not contain that commit either.
- So only what the commits that `theirs` alone contains have changed can come in, and the commits
  that `ours` alone contains tell whether it has changed the same. Both are read latest first and
  only as far as needed. Merges are not read: their deltas repeat changes of other commits.
- With several best common ancestors, the same question decides which of them is up to date for an
  element. As a rule that takes one look at the commits that separate them. The base is searched
  further back only where each of two has a change that the other one lacks, for at most 100 pairs
  of versions per element; if they are not enough, the merge is an error.
- The argument needs merges that are what `merge` makes of their two versions. A version knows
  whether it is one (one byte of its metadata). A repository finds it out by making each stored
  merge again as a merge, which takes the time that applying its changes takes. With any other
  merge among the commits, the values of both sides are compared along their parents.
- A merge whose nodes follow from their edges can take a node that no commit has removed, or keep one
  that a commit has removed. So it does change something itself. It knows these nodes, and counts as a
  commit that has changed them and nothing else. It needs the base of a node only if that stands alone.

**Correctness.** For every key the result is the standard three-way merge value with the base of the
key: a key outside the change keeps `ours`; for a key in the change, `ours == theirs` keeps it,
`ours == base` takes `theirs`, anything else is reported. Node presence cannot conflict on its own
(it is boolean), so the only remaining failure is an invalid result: an edge with an absent
endpoint. Such an edge either comes from the change (detected as `missing_endpoint` when the
endpoint's merged presence is absent) or from `ours` (its endpoint is then removed by the change,
detected as `node_in_use`). The randomized test in `tests/merge.rs` checks this characterization
against an independent three-way model on 800 merges (both directions, moving lowest common
ancestors) and `tests/python/test_merge.py` repeats it through the bindings.
`src/merge_base/tests.rs` compares merges, their change sets, bases and conflicts with their
definition by sets of commits, on random histories with repeated and crossed merges, reverts and
rebases. It does so with nodes that follow from their edges, too, and `tests/implied_nodes.rs` compares
every function that applies the rule with a model that knows sets of triples only.

**Change-set algebra.** `inverse` swaps the before and after value of every entry (`O(K)`).
`then` indexes the `K` entries of `a` and `b` in ordered maps in `O(K log K)` time (undirected
edge keys normalized to `u <= v` first). In multigraph mode the index drops projected edges
in favour of their records. A merge walk keeps a key in one map; a key in both must satisfy `a.after ==
b.before` (otherwise `IncompatibleDiffs` names it) and becomes `(a.before, b.after)`, dropped when
the two are equal. `O(K_a + K_b)` after sorting. Applying `a` and then `b` from a state that holds
every *before* value of `a` moves every key from its first before value to its last after value,
which is exactly the composed entry (three-way application elsewhere skips entries already at
their after value, see [semantics](semantics.md#changes-and-merges)); because every key is resolved
independently, the two groupings of a composition are equal whenever both are defined (checked on
random diff triples in `tests/change_sets.rs`). `diff_by_content` lists the nodes and the edges of
both snapshots in sorted order (`nodes()` / `edges()`: `O(n log n + m)` each) and merges the lists
in `O(n + m)`; when either has attributes, the attributed node and edge lists (`O(n log n + m log
d)` for the largest degree `d`) are merged the same way and their attribute maps compared. It needs
no common history.

**Histories and digests.** `node_history` / `edge_history` walk the metadata chain from the
snapshot to the root and binary-search each commit's sorted delta: `O(depth · log k)` for deltas of
`k` entries. The value at the root comes from the oldest change's *before* value (or from the
current state if nothing changed). `content_digest` feeds the canonical encoding of
[format](format.md#content-digest) to a dependency-free SHA-256 (checked against the FIPS 180-4
vectors) and caches the 32 bytes in the snapshot: the sorted node and edge lists (`O(n log n + m)`),
the attribute sections when present (the attributed lists, as above, plus their size) and the
hashing of the encoded bytes, once; then `O(1)`.

## Serialization

`to_bytes` sorts the node IDs (`O(n log n)`), writes them, then writes every edge with the binary
searched indexes of its endpoints (`O(m log n)`) and a table-driven CRC-32: `O(n log n + m log n +
bytes)`. `from_bytes` checks the checksum first, then parses with every declared count bounded by
the remaining input before allocation, and writes the version in one pass: `O(bytes + n + m)`. See
[the format](format.md).

## Traversals

- BFS marks on enqueue; DFS uses an explicit stack of iterators over neighbors, which reproduces
  the preorder of a recursive DFS that visits neighbors in ID order. Both are `O(n h + m)` time
  (a [scratch array](#algorithms-correctness-and-complexity) of visited nodes plus trie walks).

## Structure algorithms

- **Strongly connected components:** Tarjan's algorithm with an explicit frame stack (no
  recursion; tested on a 200,000-node cycle followed by a 100,000-node chain), `O(n h + m)` plus `O(n log n)` to sort the
  output. On undirected graphs every edge is traversed in both directions, giving connected
  components.
- **Topological order:** Kahn's algorithm with a min-heap keyed by ID rank, which yields the
  lexicographically smallest order. Every node enters the heap once: `O(n h + m)` plus
  `O(n log n)`. If nodes remain, a cycle is extracted from
  them by walking remaining predecessors until a node repeats, so `NotAcyclic` always carries a
  real cycle. The walk visits a node once but may read all of its predecessors to find a remaining
  one, and it keeps an array of positions: `O(n + m)`.
- **Minimum spanning forest:** Kruskal on edges sorted by `(weight, rank(u), rank(v))` with a
  temporary union-find (path halving). Allow `O(n log n)` for ID ranks
  and `O(n h + m)` to collect edges, then `O(m log m)` for the sort plus near-linear finds. The total
  order on edges makes the forest unique; self-loops are skipped.
- **Bridges and articulation points:** Hopcroft–Tarjan low links in one iterative DFS (the same
  frame stack as Tarjan's algorithm). A tree edge `p → c` is a bridge when `low(c) > pre(p)`; the
  parent edge is skipped once by edge identity, so a self-loop never counts. A non-root `p` is an
  articulation point when some child has `low(c) >= pre(p)`; the root is one when it has two or
  more DFS children. `O(n h + m)` plus sorting.
- **Dominator tree:** Lengauer–Tarjan with path compression ("simple" version, iterative DFS and
  iterative `eval`): semidominators in reverse preorder, then immediate dominators in preorder.
  `O(n)` to initialize preorder numbers, then `O(m log n)` for the reachable edges and
  ordering the result. The immediate dominator of a reachable node is unique, so the result is canonical;
  `tests/resilience.rs` compares it with the definition (removing each candidate and re-running a
  reachability search) on random graphs.
- **PageRank and label propagation:** synchronous iterations over arrays indexed by node rank
  (nodes in ID order). Before iteration both sort the IDs in `O(n log n)` and build neighbor
  lists in `O(n h + m)` with a dense handle index, or `O(n h + m log n)` with
  an `n`-entry index when handles are sparse. PageRank adds the contributions of incoming
  neighbors in rank order, plus the dangling mass, so the floating-point sum, and therefore
  every score, is the same for the same content; each iteration is `O(n + m)`. CDLP counts the
  labels of all neighbors (both arc directions on directed graphs) in a sorted buffer per node and
  takes the most frequent, smallest label on ties: `O(n + m log d)` per iteration. Both are batch
  computations over one snapshot. `pagerank_index` follows the same PageRank across versions
  approximately, by signed residual push: the L1 distance from the exact scores stays within its
  `tolerance`, reported as `error_bound` (see
  [semantics](semantics.md#incremental-pagerank-and-local-measures)).

## Dijkstra (builds)

Binary heap keyed by `(distance, ID)` with stale-entry rejection; labels change only on strict
improvement and additions are checked (a sum that would not fit is an error, not a wrapped value).
`O(m log n)` heap work plus `O(n h)` for trie walks, followed by a bottom-up construction of the
persistent label trie from the array of labels, `O(n h)` at most.

Two implementation details keep the heap cheap without changing any result:

- **Tie order through ranks.** The lineage caches the positions of its IDs in UTF-8 byte order, for
  the handles below some bound (one `u32` each). Interning never changes the relative order of
  existing IDs, so one table serves every version whose handles it covers, including sibling
  branches. A build that needs a longer table extends the cached one to the version's `bound`: it
  sorts only the `k` handles the table lacks and merges them in, `O(bound + k log bound)`, and never
  looks at handles beyond, which only other branches use. If fewer than a quarter of the handles
  below `bound` are nodes of the version (a small branch after a sibling interned many IDs), it
  sorts the version's nodes instead. An incremental update uses the table if it covers the target,
  extends it only to sort at least `bound / 4` changes, and compares the ID strings otherwise. All
  of these are the same total order, so the pop sequence — and therefore every label and witness —
  is identical (asserted by internal tests that run them side by side).
- **Distance width.** Each version keeps `weight_bound`, the largest weight ever written on its
  history. If `bound × weight_bound ≤ 2⁶⁴ − 1` (`bound` = one past the largest handle), no
  tentative distance can exceed `u64` (at most `bound − 1` settled edges plus one), so the heap uses
  `u64` keys; otherwise `u128`. Both bounds only grow along history, so the labels of any ancestor
  index fit as well. Labels always store the exact value.

On a 50,000-vertex / 300,000-arc graph this halves the time of a fresh build compared with
`(u128, &str)` heap keys (measured during development: about 31–34 ms → 13–17 ms, identical
labels); see the before/after section of [performance](performance.md).

**Reverse direction.** A reverse index runs the same algorithm on incoming buckets (directed
graphs) — distances to the root along arc direction — without building a reversed graph.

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

**Cost.** `O(k + c log c + (S + L) log Q + L h)` where `k` is the number of commits on the path
(`version_steps`), `c` the number of changes in them, `S` the `scanned_edges`, `L` the
`changed_labels`, `Q` the heap size and `h` the label-trie height (each changed label path-copies at
most `h + 1` trie nodes; `copied_blocks` counts the copies). Insertions entirely inside an
unreachable region cost `O(k + c log c)` and scan nothing (asserted on a 12,000-node graph). The
worst case is a change that improves most of the graph: the update then does the work of a full
Dijkstra, though only for the vertices that improve. Past a bounded number of label writes it
continues on a dense array in the fresh build's own loop (see
[dense working labels](#dense-working-labels)), so its persistence overhead is that bounded prefix
plus two `O(bound)` conversions.

**Conservative policy.** Removing a node or an edge or raising a weight on any commit of the path
triggers a full rebuild on the target (mode `rebuild`, with a reason). This is deliberately
conservative: a raise followed by a lowering in a later commit still rebuilds.

### Dynamic repair

With `UpdatePolicy::Dynamic` the update works on the **net** change between the two versions
(composed deltas: one before/after value per arc and node):

1. **Raised arcs** are the removed and the more expensive arcs (including arcs of removed nodes).
   The **affected region** `A` is the set of vertices whose tree path uses a raised tree arc: a
   breadth-first walk from the heads of raised tree arcs along tree children, found through the
   adjacency of the *old* version (a child `y` of `x` is an out-neighbor with `pred(y) = x`).
   Removed nodes are dropped from the labels.
2. If `|A|` exceeds half of the reachable labels, the update rebuilds instead (reason
   `more than half of the N reachable labels depend on removed or more expensive arcs`): the
   repair would cost about as much as a build, plus persistence overhead.
3. Invalidate every label in `A`. For each `x ∈ A`, scan its incoming arcs in the target and seed
   the best candidate `d(t) + w(t, x)` over tails `t ∉ A` with a label (on equal candidates the
   smallest tail ID wins). Seed improvements of inserted or cheaper arcs as in the conservative
   policy.
4. Settle with Dijkstra from all seeds, relaxing every outgoing arc of each popped vertex.

**Correctness.** A label outside `A` belongs to a tree path whose arcs all still exist at no
larger cost, so it is an upper bound on the true distance, and labels in `A` restart from
candidates that are costs of existing paths: no label is ever below the true distance. Suppose a
vertex `z` ends with a label above its true distance; take one on a shortest target path whose
predecessor `q` on that path has an exact label. If `q` was popped, it relaxed `q → z`. Otherwise
`q` kept its old label, is outside `A` and its old distance is exact; then `q → z` is a seeded
improvement, an unchanged or more expensive arc into `A` (a candidate of `z`), or an unchanged arc
into a vertex outside `A`, whose old label already satisfied the triangle inequality. Each case
contradicts the assumption. Predecessor chains stay acyclic because a label's last write happens
after its predecessor's, and untouched labels keep untouched predecessors.

**Cost.** `O(k + c log c + |A| + Σ_{x ∈ A} indeg(x) + (S + L) log Q + L h)` with the symbols of the
insertion case; the threshold bounds all but the first two terms by about one build. Tests compare
every version of random histories (4 configurations × directed/undirected × 260 steps, plus 1,000 +
1,000 campaign histories) with Bellman-Ford and check witnesses and determinism.

### Dense working labels

Path copying makes each label write cost `O(h)` trie nodes, and an update may write a label several
times before it is final (each strict improvement is a write). After `max(256, bound / 16)` label
writes, repeated writes included, an update converts its working labels to a dense array once
(`O(bound)`) and hands the array and its priority queue to the loop of a fresh build
(`algo::settle`), which pops, skips stale entries and relaxes exactly as the incremental loop does,
so the labels and witnesses do not depend on when the switch happens. The update stays
incremental: it starts from the previous labels as upper bounds and settles only the vertices
that improve or were invalidated. At the end the array is compared with the previous index's labels
and converted back with `from_dense_sharing`, which **reuses every leaf and branch of the previous
trie whose labels did not change**, including invalidated labels restored to their old values
(pointer equality is preserved, so `copied_blocks` and `Paths.diff` still see the sharing); that
comparison also counts `changed_labels`: the labels that differ, plus the invalidated labels
restored unchanged (every other written label strictly improved).

After a sparse repair with invalidations, the update compares only path-copied blocks with
the previous trie, skipping shared subtrees. It reuses restored leaves and branches too,
but `copied_blocks` still counts the temporary allocations.

Both representations, and switches after any number of writes, produce identical labels and
search counters (tests force each one and compare with Bellman-Ford); `stats["densified"]` reports the
switch, which describes the storage like `copied_blocks`: `bound` counts handles that other branches
took, too. Invalidations of the dynamic policy count as writes, and an affected region at least as
large as the threshold converts before it is invalidated. The threshold is a ski-rental choice: a
path-copied write costs more than a dense one, the conversion costs one pass over `bound` handles
each way, and counting writes rather than distinct labels bounds what an update spends before it
converts however often it rewrites a label. Updates below the threshold (local edits and
mid-sized improvements) never pay for a conversion.

**Differences of indexes.** `Paths.diff` walks both label tries and skips subtrees shared by pointer,
so its cost is proportional to the unshared label-trie nodes (32 labels each) plus sorting the
output; for an index produced by a rebuild nothing is shared and the walk is `O(N)`. The other
indexes compare their per-node tries in the same way and drop slots whose answer is the same (a
moved k-order position, a changed depth). In a spanning forest a re-rooted path holds its edges at
their other ends, so the two weights of an edge are matched by its endpoints. For the components
see [connectivity](#connectivity).

## Connectivity

A persistent disjoint-set forest stored in a persistent trie: union by size, **no path
compression** (queries never mutate shared state). Builds label components by BFS so every initial
tree has depth one, below its smallest ID (`O(n h + m)`). Union by size (of two equal
components, the one with the smallest ID takes the other) bounds every find by `⌊log₂ n⌋` parent
links, each a trie read of `O(h)`, so `connected` costs `O(h log n)`; a union path-copies two trie
paths. Incremental updates add new nodes as singletons and union inserted edges (weights never
matter); self-loops and redundant unions change nothing. No inverse-Ackermann bound is claimed
because path compression is not used. Weak connectivity of directed graphs ignores orientation
(outgoing and incoming buckets are both followed).

Removals cannot be undone in a union-find. The conservative policy rebuilds on any removal. The
dynamic policy keeps the update incremental when it can prove the components are unchanged by the
removals: every removed node must have been isolated (alone in its old component, which the
union-find answers in `O(log n)` finds without reading the node's adjacency; a self-loop does not
count), and for every removed edge a **bidirectional BFS** in the target version (sharing one budget
of `max(1024, (n + m) / 4)` adjacency entries per update; every entry examined is charged, also
by searches that succeed, and a search stops at the first entry that meets the other side) must
reconnect its endpoints. The search expands one node at a time, on the side that will have examined
fewer entries after it. No side examines more than all entries of the other side's component, so
removing the only edge between a small part and the rest costs at most twice the small part, and the
search for an edge between a hub and a leaf starts at the leaf. Ties go to the endpoint with the
smaller ID. For weak connectivity the search merges outgoing and incoming lists by neighbor ID,
counting reciprocal arcs separately.
**Correctness:** if every removed edge's endpoints stay connected in the target, any old path can be
rerouted around each removed edge, so every old component is still connected; inserted edges are
then unioned as usual, and no target component can be larger than the old components merged by the
inserted edges. A disconnecting removal, a removed node with an edge to another node or an exhausted
budget rebuilds with a reason.

**Names and differences.** The root of a component also stores the member with the smallest ID, which
names the component (`representative`): a build finds it in one more pass over the nodes, and a union
keeps the smaller of the two. `Components.diff` lists the nodes whose component has another name. For
such a node some union-find entry on the path to its root differs between the two versions, and the
first one belongs to a node of the same old and the same new component, because the links that lead
to it are the same in both. So the entries that differ, `u` of them, give every pair of an old and a
new component with a renamed node in common, in `O(u log n)` trie reads, and the smaller component of
each such pair is read from the adjacency of its version. No component is read twice, so a difference
never costs more than a pass over both versions.

## Strongly connected components (incremental)

A persistent disjoint-set forest (union by size, no path compression) whose roots store the smallest
member, as [above](#connectivity) (`StrongComponents.diff` works like `Components.diff`), a
*topological label* and a label *span*: every arc between two components goes from a smaller to a
larger label, and each component owns the interval `[label, label + span)`. Builds run Tarjan's
algorithm from the nodes in ID order and space components `2^32` apart. Each multi-node component
may also keep, in two more persistent tries:

- **boundary lists**: its members with an arc to another component, and those with an arc from
  one (a superset: members that lost such arcs may stay; a list longer than 4,096 members is
  dropped, and searches then walk that component node by node);
- a **certificate**: for every member, a parent in an *out-tree* (an arc `p → v`) and in an
  *in-tree* (an arc `v → q`) rooted at one member `τ`, with `level_out(p) < level_out(v)` and
  `level_in(q) < level_in(v)`. Following out-parents from any member strictly lowers the level and
  can only stop at `τ`, the one member without parents, so the reversed walk is a path from `τ`;
  following in-parents is a path to `τ`. Hence the component is strongly connected.

Builds get both from the Tarjan run, without extra scans. The out-tree is the depth-first tree
restricted to the component (every member's tree path from the first member visited, `τ`, stays
inside the component), with depth-first indices as levels. The in-tree uses the low links: a
member `v ≠ τ` has `low(v) < index(v)`, found either through an arc `v → w` to a node still on the
stack with `index(w) = low(v)` (then `in_parent(v) = w`) or through a tree child `c` with
`low(c) = low(v)` (then `in_parent(v) = c`), and `level_in(v) = (low(v), −index(v))` compared
lexicographically, with `level_in(τ) = (index(τ), −∞)`. A child has the same low link and a larger
index, hence a lower level; for `w` either `low(w) < index(w) = low(v)`, or `low(w) = index(w)`,
which makes `w` the component's first member `τ`, the minimum. Both `w` and `c` belong to `v`'s
component. The same
run also flags the arcs between components it meets (an arc to a node whose component is already
complete, or the tree arc into a component's first member), which gives the boundary lists.

**Insertions** follow the ordered searches of Pearce and Kelly (JEA 2007) and Haeupler et al.
(TALG 2012). For a new arc `x → y` between components `X` and `Y` with `label(X) < label(Y)` the
order stays valid: `O(log n)` finds, plus `x` and `y` entering the boundary lists of `X` and `Y`.
Otherwise, if no arc enters `X` from another component (`X` is a *source*), no path reaches `X`
and the arc closes no cycle. Every other arc out of `X` already leads above `label(X)`, so `Y`,
below `X`, is its lowest successor, and `X` moves into the lower half of `Y`'s interval.
Symmetrically, if no arc leaves `Y` for another component (a *sink*), `X` is its highest
predecessor and `Y` moves into the upper half of `X`'s interval. Both halves stay inside the
interval they split, and every other component keeps its own, so every arc stays ordered. Arcs
inserted by the same update and not processed yet are ignored here (and ordered when their turn
comes). The check reads the arcs of `X`'s (or `Y`'s) listed members, or of the single node, until
it meets another component: usually one entry, at most the arcs a search would read first. A new
node, for example, gets the highest label and moves below the target of its first arc instead of
searching from it.
When neither end qualifies, a needed list is missing or the interval to split holds one label,
the index collects `F`, the
components reachable from `y` through labels at most `label(X)`, and `B`, the components reaching
`x` through labels at least `label(Y)`. Every component on a path `Y ⇝ X` lies in that label range,
so the arc closes a cycle exactly when `X ∈ F`, and the components that merge are `F ∩ B`. The
label/span pairs of `F ∪ B` are pooled, sorted and handed out in the order `B \ M`, the merged
component, then `F \ M`, each side keeping its relative order. Members of `B` never move up
(the `i`-th smallest member of `B \ M` receives the `i`-th smallest pooled label, which is at most
its own) and members of `F` never move down, so every arc to or from the rest of the graph stays
correctly ordered, and arcs inside `F ∪ B` go from `B` to `F` or into the merged component. The
searches enter a component with a boundary list once and leave it only through its listed
members' arcs, which is exact because every arc leaving the component starts at a listed member.
Cost: the arcs of the listed members of `F ∪ B`'s multi-node components and every arc of its single
nodes. A merged component's lists are its parts' lists (a single node stands for itself) filtered
to the members that still have an arc leaving it; it has no certificate. The searches of one
update share a budget of `max(1024, (n + m) / 4)` adjacency entries; a search step costs a few
times a step of Tarjan's algorithm, so past that point a rebuild is cheaper, and the index rebuilds
with a reason. An arc whose label interval covers at least a quarter of `[0, next label)` may close
a cycle through a quarter of the graph; an update whose cycles run through most of the graph must
rewrite most union-find entries, which costs about as much as a rebuild whatever the method. Such
arcs are therefore processed first (widest first), each with searches (the checks
for a source or sink end included) limited to `max(1024, (n + m) / 64)` entries: an update of that
kind rebuilds after a sixty-fourth of the graph instead of a quarter, while a wide arc whose searches
stay small (for example between two short chains far apart in the order) is still processed
incrementally.

**Removals** (dynamic policy). An arc between two components never changes the partition and keeps
the order valid. For an arc `x → y` removed inside a component `C` with a certificate: if the arc is
in neither tree, nothing changes. If it is `y`'s out-tree arc, `y` takes another predecessor `w`
in `C` (an arc that is neither removed nor a pending insertion) with `level_out(w) < level_out(y)`;
if it is `x`'s in-tree arc, `x` takes a successor with a lower in-level. Levels never change, so
every member keeps a valid parent and the certificate proves `C` strongly connected again. A repair
reads one adjacency list, of which it takes at most 64 entries more than the end of `x → y` with
fewer arcs has, and at most half of what is left of the budget below: at a hub, a search from the
other end can need a few entries only. When it finds no such neighbor, or `C` has no
certificate, a bidirectional BFS restricted to `C` looks for another path `x ⇝ y`, always on the
side that will have examined fewer entries, as in the connectivity index. Repairs and
searches of one update share a second budget of `max(1024, (n + m) / 4)` entries. If every
removed arc of `C` is covered, `C` is still strongly connected: without a certificate because any
path through a removed arc can be rerouted; with one by induction over the levels — a member whose
out-tree arc was bypassed is reached from its old parent, whose level is lower and which is
therefore reached from `τ`, and symmetrically for the in-tree. A certificate that needed a bypass is
dropped (its tree now has a gap), as are certificates of merged components.
Otherwise (and when a member node is removed) Tarjan's algorithm runs on `C`'s surviving members
only, which yields the pieces' certificates and boundary lists as in a build (the arcs into `C`
from outside come from `C`'s entry list); the pieces, in topological order, receive consecutive
sub-intervals of `C`'s interval, so
arcs between pieces and to the rest of the graph stay ordered. Recomputing components that hold
more than half of the target's nodes, or an interval too small to split, rebuilds with a
reason.
`reaches(u, v)` answers `false` in `O(log n)` when `label(u's component) > label(v's)`, and
otherwise searches forward from `u` through components whose labels lie between the two.

## Triangles (incremental)

Builds orient edges from smaller to larger `(adjacency length, ID)`. A loop counts once in
that length but never enters a forward list or counts towards clustering degrees. One pass
builds the forward lists, each at most `√(2m)` long. Intersecting them finds each triangle once
from its smallest vertex: `O(n h + m^{3/2})`, and `O(n h + m)` on a star, plus ID ranking.
Inserting or removing an edge `{u, v}` creates or
destroys exactly the triangles `{u, v, w}` for the common neighbors `w` of `u` and `v` in the graph
"previous version, minus the removals processed so far, plus the insertions processed so far"; edges
of one batch are processed one at a time against that graph, so a triangle formed by several new
edges is counted once (by the last of them). Common neighbors come from walking the smaller
neighborhood and binary searching the larger: `O(min(d_u, d_v) · log max(d_u, d_v))` per edge. Only
the nodes whose count changes are written. An update rebuilds before it walks a list with which it
would scan more than `max(4096, 2 (n + 2m))` entries.

## Core numbers (incremental)

The index keeps a **k-order** (Zhang, Yu, Zhang and Qin, ICDE 2017): a total order of the nodes
listing every node with core number `k` (level `O_k`) before every node with core number `k + 1`,
such that every node has at most `core` neighbors after it. Lemma 5.1 of that paper: an order with
`O_0 O_1 …` blocks is a k-order of the graph if and only if `deg⁺(v) <= core(v)` for every `v`, where
`deg⁺(v)` counts the neighbors after `v`. Builds peel a node of minimum remaining degree at every
step (smallest-last order, which is the paper's "small `deg⁺` first" heuristic): the running
maximum of the removed degrees is the core number, the removal order is a k-order and each node's
remaining degree when removed is its `deg⁺`. `O(n h + m)` with a bucket queue, which holds the nodes
of one degree in ID order at first, plus `O(n log n)` to obtain that order.

Each node's entry (core number, `deg⁺`, a `u64` position label inside its level, and the previous
and next node of its level) lives in a persistent trie; each level is a doubly linked list whose
endpoints and size live in a second persistent trie indexed by core number, so an update copies
the paths of the levels it changes and shares every other level (all of them after an empty
commit, a reweight or `with_policy`). Labels start `2^20` apart; inserting after a node whose
gap is exhausted spreads the following nodes of the level out again until the stretch averages at
least `2^12` per node (or the level ends). Exhausting the `u64` range at a level's end rebuilds.

**Insertion** of `{u, v}` (both policies; Algorithm OrderInsert of the paper). Let `r` be the
endpoint that comes first and `K = core(r)`. Only nodes of `O_K` can change, by one (Theorem 3.2,
Sarıyüce et al. and Li, Yu and Mao). `deg⁺(r)` grows by one; if it is still at most `K` the order is
valid and nothing changes (Lemma 5.2) — the common case, `O(log n)`. Otherwise the nodes of `O_K`
are visited in order from `r`, jumping through a min-heap of labels to the nodes with a candidate
neighbor before them (nodes before `r` cannot change, Lemma 5.3): a visited node `w` with
`deg*(w) + deg⁺(w) > K` (`deg*` = candidate neighbors before it) becomes a candidate and gives its
later neighbors in `O_K` one more `deg*`; a node with `deg*(w) > 0` that does not qualify stays in
`O_K` with `deg⁺(w) += deg*(w)` and evicts the candidates whose support drops to `K` or less, in
cascade (Algorithm RemoveCandidates). At the end the surviving candidates are exactly the nodes
whose core number becomes `K + 1` (their support counts the neighbors in the new `(K+1)`-core);
they move to the front of `O_{K+1}` in their old order, and evicted candidates are re-linked right
after the node that evicted them, which keeps `deg⁺ <= core` everywhere (Theorem 5.1). Cost:
`O(Σ_{w ∈ V⁺} deg(w) · log n)` for the visited set `V⁺`, which the paper bounds by the *order
core* of `r` and measures to be a small multiple of the nodes that actually change.

**Removal** (dynamic policy; Algorithm OrderRemoval). The endpoint that comes first loses one
`deg⁺`. The nodes whose core number drops from `K` to `K - 1` are found by the traversal of
Sarıyüce et al.: a node with core `K` drops when fewer than `K` of its neighbors have core at least
`K`, which can make neighbors drop (counts are computed lazily and decremented as nodes drop).
Then, in drop order, each dropped node moves to the end of `O_{K-1}` with `deg⁺` = its neighbors
of core at least `K` plus the dropped nodes not moved yet, and its neighbors left in `O_K` before
it lose one `deg⁺`. A node's new `deg⁺` is at most the count that made it drop, so it is below `K`
and the order stays valid. Cost: `O(Σ_{w ∈ V*} deg(w))` plus the lazy counts of their neighbors.

Every update processes its edges one at a time (removals against the previous version, then
insertions against the target) and stops with a reason once its work — adjacency entries scanned
plus labels reassigned — exceeds `max(4096, n + 2m)`. `src/tests.rs` checks the whole k-order
(levels, links, labels, every `deg⁺`) and the core numbers against a fresh decomposition after
every step of random histories under both policies.

## Maximum flow and minimum cut (incremental)

The index stores one maximum flow as net flows per node pair (persistent per-node buckets of the
nonzero values), its value and the source side `S` of the **minimal minimum cut**: the nodes
reachable from the source in the residual graph. `S` is the same for every maximum flow (it is the
intersection of all minimum cuts' source sides), so it is canonical, and the arcs leaving it are
saturated with total capacity equal to the value. Builds run Dinic's algorithm (BFS level graphs,
blocking flows by iterative DFS with current-arc pointers).

- **Insertions and capacity increases** keep the previous flow feasible and only add residual
  capacity, so the new `S` contains the old one. The index searches only from the residual arcs that
  the update created from `S` to outside `S` (before the update such an arc had no residual
  capacity, otherwise its head would have been in `S`). If that search misses the sink, no
  augmenting path exists: the previous flow is still maximum and `S` grows by the nodes found.
  Finding them reads both adjacency lists of every node found and tests the residual neighbors, so
  the cost follows the degrees of the new members, not only their number, but it is no search over
  the whole source side. `S` is a persistent set of handles, so adding `g` found nodes copies only
  the trie paths to them (`O(g log n)`) and shares every other block with the previous index; this
  is the reuse of the previous solution's search trees that Kohli and Torr use for dynamic graph
  cuts. If the search reaches the sink, Dinic continues from the previous flow. A flow of value 0
  has nothing to continue from: once the sink is reachable the update *is* a solve from zero, and
  the search only delayed it. So the search then gets at most `max(4096, ⌊|S| · m / (2n)⌋)` entries.
  The second term is an estimate of an eighth of a level search over `S`, with the average degree
  (about `4m / n` entries per node: both lists of each node, read and tested); when it reaches the
  sink or spends that budget, the update solves from zero and reports a rebuild with that reason.
  The waste is at most that budget. It can be more than an eighth of the first level search of the
  solve that follows: on small graphs, where the floor of 4,096 entries allows a complete search,
  and where `S` has fewer arcs than the average degree suggests.
- **Removals and capacity decreases** rebuild under the conservative policy. Under the dynamic
  policy they may leave the flow and the cut alone: if no pair carries more than its new capacity,
  the flow stays feasible, and if no residual arc from a node of `S`, removed or not, to a remaining
  one closes, the source still reaches all of `S` that remains. Then the search above decides,
  starting from `S` without the removed nodes. Otherwise a previous flow of 0 rebuilds, since
  computing `S` anew is all a solve from zero does until it finds a path. A positive one is
  repaired: the flow on every pair whose new capacity is too small is cut back first, all pairs
  before any rerouting, so that the surplus and deficit one node gets from different pairs cancel
  (cutting both arcs of a path leaves its middle balanced). Then each node's net surplus, in ID
  order, is sent along residual paths to a node with a deficit or to a terminal, and the remaining
  deficits are filled from a terminal (removed nodes need no conservation). By flow decomposition a
  surplus always has a residual path to a deficit or a terminal, and a deficit one from a terminal,
  so the repair leaves a feasible flow; Dinic then restores maximality. If nothing is left of the
  flow and Dinic still finds one, that was a solve from zero, reported as a rebuild. A search that
  found no path would rebuild with its own reason, distinct from the budget's.

The value is recomputed as the net flow out of the source, and `src/tests.rs` checks capacity,
conservation, maximality (no residual source–sink path) and the cut against fresh builds after
every step of random histories. Repairs whose rerouting searches exceed
`max(4096, 4 (n + 2m))` adjacency entries rebuild with a reason. Dinic phases are not budgeted
(the cut-reuse search hands the adjacency lists it read to Dinic). Continuing from a feasible flow
keeps Dinic's worst case, at most `n − 1` phases of a BFS and a blocking flow (`O(n² m)`), but it
can cost more than a solve from zero on the same version: the previous flow may force augmenting
paths of many different lengths, one phase each. With `k` disjoint unit-capacity matching chains
whose old matching is shifted by one position, the warm start needs `k + 1` phases and a fresh
solve two (`a_warm_start_may_take_more_phases_than_a_fresh_solve` in `tests/max_flow.rs`).

## Minimum spanning forest (incremental)

The index keeps the forest of `minimum_spanning_forest`: Kruskal's forest for the order of edges
by `(weight, smaller endpoint ID, larger endpoint ID)`. No two edges are equal in that order, so
the minimum spanning forest `F(G)` is unique, and every update below changes `F` exactly as the
graph changes; the result always equals a fresh build. Each tree is rooted and every node stores
its parent and the weight of the edge to it in a persistent trie; builds root each tree at the
middle of one of its longest paths (three breadth-first searches over the forest, `O(n)`, after
Kruskal's `O(m log m)`), and the index visits the trees by their smallest ID.

An update applies the net changes of the version path (the conservative policy: the insertions and
non-increasing weights of every commit) as a sequence of single-edge changes, keeping `F` equal to
the forest of each intermediate graph:

1. Forest edges that got cheaper keep their place (by the cut property, an edge that is the
   lightest across a cut stays so when it gets lighter, and no other edge's cut changes): their
   stored weights are rewritten. Non-forest edges that got more expensive or disappear do not
   change `F` (by the cycle property they stay the heaviest edge of a cycle, or vanish): nothing
   is written. Non-forest edges that got cheaper are set aside for step 4.
2. **Cut rule** (dynamic policy). Each forest edge that disappears or gets more expensive is
   removed from `F`, splitting a tree `T` into `T₁` and `T₂`. Every remaining forest edge is still
   the lightest edge across its own cut, and the edges between `T₁` and `T₂` are the only ones
   crossing the new cut, so `F` minus the edge plus the lightest crossing edge, if any, is the
   forest of the graph after the change; an edge that only got more expensive crosses its own
   cut and competes with its new weight. Every forest edge of this phase existed in the previous
   version, so both trees are found by breadth-first searches over the previous version's
   adjacency (a neighbor `z` of `y` is a tree neighbor when it is `y`'s parent or `y` is its parent),
   and entries of the other tree are the crossing edges, read with their weights in the
   intermediate graph (net new weights; edges removed, edges set aside for step 4 and cuts already
   processed skipped). The two searches advance one adjacency entry at a time in turn and stop when
   one of them has read its whole tree, so the cost is at most twice the entries of the side with
   fewer entries, `2 min(vol(T₁), vol(T₂)) + 1`; the side read is then re-rooted at the endpoint of
   the replacement edge (at most its size in link writes) and hung below the other endpoint.
3. Nodes that disappear are isolated by then (all their edges were removed) and leave the trie;
   new nodes enter as roots.
4. **Cycle rule** (both policies). Each inserted edge, or set-aside cheaper edge, `{u, v}` (in the
   edge order, so a later one never replaces an earlier one) is compared with the heaviest edge on
   the tree path between `u` and `v`. If it is lighter it replaces that edge, otherwise `F` stays
   (the cycle property for the new cycle; every other cycle keeps its heaviest edge). The path is
   found by climbing parent links from `u` and from `v` in turn, recording the nodes passed: the
   first node one climb reaches that the other has passed is the lowest common ancestor, because
   the ancestors above it are reached only after it. A path of `ℓ` edges whose longer half has `h`
   edges costs at most `2h + 2 ≤ 2ℓ + 2` link reads. The replaced edge cuts off the subtree holding
   one endpoint; that subtree is re-rooted at the endpoint along the climbed path and hung below
   the other endpoint. If both climbs end at a root, the edge joins two trees: `d_u + d_v + 2`
   reads for the depths `d` in the current rooting, and the shallower endpoint's tree (on a tie
   that of the smaller ID) is re-rooted along its climb.

Every link read or written costs a trie lookup or a path copy (`O(log_32 n)`), and the
alternating searches keep their visited nodes in hash sets. Neither rule has a polylogarithmic
bound: a tree path or the smaller side of a cut can hold most of the graph, as on the `chain`
workload, whose forest is a path. Dynamic trees (link-cut trees for path maxima, Euler-tour trees
with the levels of Holm, de Lichtenberg and Thorup for replacement edges) bound both
polylogarithmically, but their amortized bounds do not survive branching (an expensive operation
can be repeated from the same old version) and they have no simple persistent design. The work of
one update (entries read by the cut rule, links read, and links reversed by re-rootings) is budgeted
at `max(4096, n + 2m)`, about the cost of a fresh build in the same units; past it the index
rebuilds with a reason. The single link that a cut, a reattachment or a lower weight sets is not
counted: these are at most two writes per changed edge. `src/msf.rs` unit tests check the path
search, the tie order of the heaviest edge, the replacement search and the
forest's structure (links are edges with their weights, no cycles, counts and total) after every
step of random histories; `tests/spanning_forest.rs` compares every version with Kruskal on a
plain map model and with a cycle-property certificate.

## Dominator trees (incremental)

Each reachable node's entry — immediate dominator, depth in the tree and one jump pointer, 12
bytes — lives in a persistent vector, so an update path-copies the entries it rewrites and shares
the rest with the previous index. Jump pointers follow Myers' skew-binary scheme: the jump of a
child of `p` is `jump(jump(p))` when `p`'s two jumps span equal depths and `p` otherwise, so the
depth of a jump target depends only on the node's depth, and the ancestor at a given depth, the
nearest common ancestor and `dominates(a, b)` (whether `a` is the ancestor of `b` at `a`'s depth)
take `O(log d)` steps. Pre- and postorder intervals would answer dominance in `O(1)`, but a moved
subtree would shift the intervals of much of the tree; jump pointers change only inside moved
subtrees, whose depths change anyway. Builds run Lengauer–Tarjan (simple version, iterative).

**Insertions** (both policies) follow the depth-based search (DBS) of Georgiadis, Italiano, Laura
and Santaroni (arXiv:1604.02711). For an arc `x → y` between reachable nodes let `c = nca(x, y)`.
Nothing changes if `y = c` or `c` is `y`'s immediate dominator. Otherwise a node `w` is affected
(its immediate dominator changes) if and only if `depth(w) > depth(c) + 1` and some path from `y`
to `w` uses only nodes of depth at least `depth(w)` (their Lemma 2.5, refining Alstrup and
Lauridsen), and the new immediate dominator of every affected node is `c` (Lemma 2.4, after
Ramalingam and Reps). The search computes, for the nodes deeper than `depth(c) + 1`, the largest
"minimum depth along a path from `y`": a max-priority queue keyed by depth (equal depths in the
order found) holds affected nodes, starting with `y`; from an affected node at level `ℓ` a
depth-first scan follows arcs into nodes deeper than `ℓ` (reached with bottleneck `ℓ`, hence not
affected, and scanned at once) and queues the reached nodes of depth in `(depth(c) + 1, ℓ]`
(affected). Each node is visited once, at its largest bottleneck. The scanned nodes are exactly the
subtrees of the affected nodes (DBS invariant 5 for one inclusion; for the other, every descendant
of `w` is reachable from `w` through descendants, which are deeper), so the same pass rewrites their
depths and jump pointers, in order of old depth: an affected node moves under `c`, every other
scanned node keeps its immediate dominator, which comes first. Cost: the `s` scanned nodes and their
outgoing arcs (`O(log n)` per queue operation), plus `s` rewritten entries. The `kn` term of the
paper's `O(m min{k, n} + kn)` bound for `k` insertions is this depth maintenance: an arc that
bypasses a node high in a deep tree moves its whole subtree.

An arc `x → y` from a reachable into an unreachable node makes the set `N` of nodes reachable from
`y` through unreachable nodes reachable. In the graph "previous version plus `x → y`, minus the
arcs from `N` into the previously reachable part" every path from the root into `N` enters through
`x → y`, so `y`'s immediate dominator is `x` and the other nodes of `N` get the dominators of the
subgraph induced by `N` from `y` (Lengauer–Tarjan on `N` alone, option (b) of Georgiadis et al.);
hung under `x`, that tree is exact for that graph. The arcs from `N` into the old part are then
inserted one head at a time: an arc `u → z` with `u ∈ N` acts like `x → z` (`nca(u, z) =
nca(x, z)`), so one search per head covers every arc into it. Cost: `N` and its arcs three times
(the search for `N`, Lengauer–Tarjan and the collection of the arcs into the old part), plus one
search per head.

One update processes its removals first (dynamic policy), then the inserted arcs one at a time in
ID order. Arcs not processed yet, and arcs from a new part `N` not inserted yet, are invisible to
every search and to Lengauer–Tarjan, so each step works on a graph for which the current tree is
exact: the precondition of every lemma above.

**Removals** (dynamic policy) work on the graph `G'` = previous version minus the removals. A
removed arc `u → v` *hits* `v` when `u` was reachable and `v` does not dominate `u`; a removed
reachable node is hit itself. Other removed arcs change nothing: an arc out of an unreachable node
lies on no path from the root, and an arc into a dominator of its tail on no simple one. The index
takes the subtree of each hit node's immediate dominator in the previous tree, and the outermost
of nested subtrees. A subtree `T` rooted at `s` is self-contained: (1) every arc from a reachable
node into `T \ {s}` starts in `T` (if `s` dominates the head of an arc whose tail is reachable, it
dominates the tail), and (2) every change lies in `T \ {s}`. So every path from the root to a node
of `T` reaches `s` and then stays in `T`, and the dominators of `v ∈ T` in `G'` are those of `s`
plus those of `v` in the subgraph of `G'` induced by `T` from `s`: Lengauer–Tarjan on that
subgraph. Nodes outside every subtree keep their dominators: an old path to one of them that
crossed a subtree entered at its root `s` and left it from a node `t`, and in `G'` its part inside
the subtree can be replaced by a path from `s` to `t` inside the subtree — unless `t` became
unreachable. The arcs leaving the subtree from such a `t` are then removed in effect: their heads
are hit too, and the subtrees grow (the immediate dominator of such a head dominates `t`, so the
new subtree holds both ends) until no node that became unreachable has an arc leaving its subtree.
Subtrees are enumerated in the previous version by a search from `s` through nodes deeper than
`s`: an arc from a descendant of `s` enters a descendant exactly when its head is deeper than `s`
(the head's immediate dominator lies on the tail's ancestor chain), and every descendant is
reachable through descendants. Cost: the subtrees and their arcs (enumeration, Lengauer–Tarjan
`O(m_T log n_T)`, rewritten entries). Subtrees holding more than half of the previous version's
reachable nodes rebuild with a reason; a node hit under the root does so at once, without
enumerating its subtree. The decremental algorithm of the paper recomputes the same subtree with
SNCA.

Every update stops with a reason before its work — adjacency entries examined plus node entries
written, without those that a recomputation leaves as they are — exceeds
`max(4096, ⌊(n + 2m) / 4⌋)`, checked inside the searches and inside the local Lengauer–Tarjan runs;
an incremental step costs about three times a step of a fresh build. The unit tests in `src/dominators.rs` compare the
search's affected nodes with Lemma 2.5 evaluated by brute force and with fresh builds, and every
entry (depth, jump pointer, the tree itself) with a fresh Lengauer–Tarjan run after every step of
random histories under both policies, with and without the budgets; `tests/dominators.rs` compares
random branching histories with the definition (deleting a candidate dominator and retesting
reachability) and with `dominator_tree`.

## Determinism

All algorithms iterate buckets in ID order and break queue ties by ID, so results depend only on
the logical content of the version (and, for incremental updates, on the sequence of versions the
index went through). `tests/static_algorithms.rs` rebuilds the same graph with six shuffled
insertion orders and checks identical BFS/DFS orders and witnesses.

The same holds for what the incremental indexes decide and count. A handle is the place at which the
lineage first saw an ID, on whatever branch, and `bound` counts the IDs of other branches too, so an
index that followed them would do other work, or rebuild, because of a branch that was dropped.
Indexes take changed nodes and edges in ID order; what a search meets from there on follows, because
adjacency lists have that order, too. Budgets grow with `n` and `m`. Strong components and
core numbers sort the starting nodes on every build:
`O(n log n)` comparisons. Cached [ranks](#dijkstra-builds) replace string comparisons with
integer comparisons, not the sort. `src/tests.rs` follows every kind of index
along random histories on two lineages that differ in discarded branches only, with budgets small
enough to run out, and compares modes, reasons, counters and results. What handles decide is the
storage: which nodes share a block, so `copied_blocks`, and when an update of shortest paths is worth
a [dense array](#dense-working-labels).
