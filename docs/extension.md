# Extension API (Rust)

Add a versioned algorithm without touching storage internals: implement
[`IncrementalAlgorithm`](https://yoichiozaki.github.io/chronograph/rustdoc/chronograph_core/trait.IncrementalAlgorithm.html)
and wrap it in an `Index`. The library validates the lineage and ancestry exactly as for the
built-in indexes and passes your code a consistent description of the changes.

```rust
use chronograph_core::{DeltaPath, IncrementalAlgorithm, Index, Result, Snapshot, Updated};

/// Number of self-loops in a version.
struct SelfLoopCount;

impl IncrementalAlgorithm for SelfLoopCount {
    type State = u64; // must own its data: no borrows of views or iterators

    fn build(&self, view: &Snapshot) -> Result<u64> {
        let mut n = 0;
        view.for_each_edge(|u, v, _| n += u64::from(u == v));
        Ok(n)
    }

    fn advance(&self, previous: &u64, delta: &DeltaPath<'_>, _target: &Snapshot) -> Result<Updated<u64>> {
        let mut n = *previous;
        for e in delta.net_edges().into_iter().filter(|e| e.u == e.v) {
            match (e.before.is_some(), e.after.is_some()) {
                (false, true) => n += 1,
                (true, false) => n -= 1,
                _ => {}
            }
        }
        Ok(Updated::incremental(n))
    }
}
```

```rust
let idx = Index::build(SelfLoopCount, &v1)?;   // mode Build
let next = idx.at(&v2)?;                         // v2 must be v1 or a descendant
println!("{} self-loops ({:?})", next.state(), next.mode());
```

## Contract

- `build(view)` computes the state from scratch. `advance(previous, delta, target)` derives the
  state for `target` from the state of the index version. Return:
  - `Updated::incremental(state)` — derived from the delta (mode `Incremental`);
  - `Updated::rebuild(reason)` — the library calls `build(target)` (mode `Rebuild`, reason kept);
  - `Updated::rebuilt(state, reason)` — you recomputed yourself.
- Returning `Err` (for example `Error::algorithm("...")`) aborts that call only: graphs, snapshots
  and the previous index are untouched (tested in `crates/chronograph-ext-example`).
- `Index::at` rejects other lineages (`UnrelatedLineage`) and non-descendants (`NotDescendant`) and
  returns a cheap clone for the same version. `Index` is generic: no dynamic dispatch.
- `State: Send + Sync + 'static`. Indexes are cheap to clone and can be shared across threads.
- Users can [cancel](semantics.md#cancellation) `build` and `advance` like the built-in indexes: the
  visitors and queries of the library look at the token, and loops of your own that run for more
  than a few milliseconds call `chronograph_core::cancel::poll()` once per step. It then unwinds the
  stack: destructors run, and the previous index stays as it is. Do not poll while a lock is held or
  while something that outlives the call is half-written.

## Read interface

`Snapshot` is the immutable view: `node_count`, `edge_count`, `is_directed`, `has_node`,
`has_edge`, `weight`, `nodes`, `edges`, `neighbors`, `predecessors`, `out_degree`, `in_degree`,
lineage queries (`history`, `is_ancestor_of`, `depth`, `version_id`), and the allocation-free
visitors `for_each_node(|id| …)` and `for_each_edge(|u, v, w| …)` (unspecified order, each
undirected edge once; they build no result list and keep their traversal state on the stack, so
they allocate nothing unless the closure does).

`DeltaPath` describes the commits between the index version and the target:

| Method | Returns |
|---|---|
| `version_steps()` | number of commits on the path |
| `is_directed()` | directedness of the lineage |
| `steps()` | per-commit `CommitChanges` (oldest first) with `version_id()`, `message()`, `timestamp()` and `time()` ([below](#when-a-commit-was-made)), `nodes()` and `edges()` (in unspecified order), and `attrs()`: `AttrChange { u, v, key, before, after }` for node attributes (`v` is `None`) sorted by ID and key, then edge attributes sorted by `(u, v)` and key (undirected edges with `u <= v`), so the sequence does not depend on the order in which IDs were first used |
| `net_nodes()` / `net_edges()` | net `NodeChange { id, before, after }` / `EdgeChange { u, v, before, after }` from the index version to the target; intermediate states that cancel out are dropped |
| `net_attrs()` | net `AttrChange`s from the index version to the target, in unspecified order (undirected edges with either endpoint first); changes that cancel out are dropped |

`None` attribute values mean *not set*.

Per-commit changes let an algorithm be conservative about intermediate states (as the built-in
indexes are under `UpdatePolicy::Conservative`); net changes suit algorithms that only care about
the endpoints (such as the self-loop counter, which handles deletions incrementally, or the
built-in indexes under `UpdatePolicy::Dynamic`).

### When a commit was made

`CommitChanges::timestamp()` is the timestamp that was given for the commit, as
`Snapshot::timestamp` reads it, and `None` without one. `CommitChanges::time()` is the
[time](semantics.md#timestamps-and-time-travel) of the commit, by which `as_of` finds it: its
timestamp or, without one, that of its nearest ancestor with a timestamp. So a commit has inherited
its time if `timestamp()` is `None` and `time()` is not; both are `None` if no commit up to it has a
timestamp. The ancestor may lie before the version of the index: `advance` need not look for it.
Times never decrease from one step to the next. `build` finds the timestamps of the whole history in
`Snapshot::timeline`.

An index can move to a version [without history](semantics.md#endless-histories-without_history).
That version is no step, since it repeats the content and the time of the one before. A measure of
the history then goes on from what it had, while a new index knows only what came after.

## Example crate

[`crates/chronograph-ext-example`](../crates/chronograph-ext-example) depends only on the public
API and implements `SelfLoopCount`, `OutDegreeHistogram` and `LongestPause`. The last one is a
measure of the history and uses the timestamps: the longest time between two commits that have one.
It passes over the commits without a timestamp, whose time is only inherited. The histogram stores only
`degree -> count` (no per-node map): `advance` collects the net degree change of each node the
delta touches, reads those nodes' new degrees from `target` and moves them between buckets.

The first two differ in what a branch costs. The self-loop count costs what the change costs. The
histogram is one map behind an `Arc`, and `Arc::make_mut` copies all of it as soon as a degree
changes. A version whose net changes leave every degree as it was (an empty or reweight-only
commit) shares its parent's map; every other version holds a full copy, so a commit of one edge
costs time and memory in proportion to the number of *distinct* degrees:

```rust
// 512 nodes with 512 different out-degrees: node i has an edge to every node before it.
let ids: Vec<String> = (0..512).map(|i| i.to_string()).collect();
let mut g = Graph::directed();
g.add_nodes(&ids)?;
for (i, u) in ids.iter().enumerate() {
    g.add_edges(ids[..i].iter().map(|v| (u, v, 1)))?;
}
let base = Index::build(OutDegreeHistogram, &g.commit("one node per degree"))?;

g.add_edge("0", "1", 1)?; // node 0 joins node 1: degree 0 goes, degree 1 has two nodes
let next = base.at(&g.commit("one edge"))?;
assert_eq!(next.state().histogram().len(), 511);
assert!(!next.state().shares_histogram_with(base.state())); // the other 510 were copied
```

That is acceptable here, because `m` edges allow at most `2 * sqrt(m) + 1` distinct degrees (512
for the 130,816 edges above, three on a grid of any size). It is not for a state with an entry per
node or edge: every retained sibling would hold a copy as large as the graph. Cut such a state into
pieces with their own `Arc`, for example `Vec<Arc<[u64; 256]>>`, and call `Arc::make_mut` on the
pieces a change touches. An update then copies those and the list of pointers.

The tests of the crate run the first two algorithms on two branches and on deletions against fresh builds
and an independent count from the edge list, check that retained empty, reweight-only, one-edge and
node-removal siblings of a 20,000-node base stay correct and what they share, compare the longest
pause on a tree of commits with one computed from the parents, run the example
above, and check that a failing user algorithm leaves everything intact and that an explicit
rebuild request is honored. `scripts/verify.py --profile dist` also compiles a separate Cargo
project outside the workspace against `chronograph-core`.
