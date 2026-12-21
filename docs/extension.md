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
| `steps()` | per-commit `CommitChanges` (oldest first) with `version_id()`, `message()`, `nodes()` and `edges()` (in unspecified order), and `attrs()`: `AttrChange { u, v, key, before, after }` for node attributes (`v` is `None`) sorted by ID and key, then edge attributes sorted by `(u, v)` and key (undirected edges with `u <= v`), so the sequence does not depend on the order in which IDs were first used |
| `net_nodes()` / `net_edges()` | net `NodeChange { id, before, after }` / `EdgeChange { u, v, before, after }` from the index version to the target; intermediate states that cancel out are dropped |
| `net_attrs()` | net `AttrChange`s from the index version to the target, in unspecified order (undirected edges with either endpoint first); changes that cancel out are dropped |

`None` attribute values mean *not set*.

Per-commit changes let an algorithm be conservative about intermediate states (as the built-in
indexes are under `UpdatePolicy::Conservative`); net changes suit algorithms that only care about
the endpoints (such as the self-loop counter, which handles deletions incrementally, or the
built-in indexes under `UpdatePolicy::Dynamic`).

## Example crate

[`crates/chronograph-ext-example`](../crates/chronograph-ext-example) depends only on the public
API and implements `SelfLoopCount` and `OutDegreeHistogram`. Both keep branching cheap: an update
costs time and memory in proportion to the change, never to the graph. The histogram stores only
`degree -> count` (no per-node map): `advance` collects the net degree change of each node the
delta touches, reads those nodes' new degrees from `target` and moves them between buckets, and a
version whose net changes leave every degree as it was (an empty or reweight-only commit) shares
its parent's histogram allocation. Its tests run both on two branches and on deletions against
fresh builds and an independent count from the edge list, check that retained empty,
reweight-only, one-edge and node-removal siblings of a 20,000-node base stay correct without
copying, check that a failing user algorithm leaves everything intact, and that an explicit
rebuild request is honored. `scripts/verify.py --profile dist` also compiles a separate Cargo
project outside the workspace against `chronograph-core`.
