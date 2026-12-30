# Algorithm library

`chronograph.algorithms` (Rust: `chronograph_core::algorithms`) is a library of static graph
algorithms in the spirit of NetworkX: more than 300 functions over any
[`Snapshot`](python-api.md), from traversal and shortest paths to communities, isomorphism,
planarity, tree decompositions and layouts. `chronograph.generators` adds 40 classic, named and
seeded random graphs. Where the [incremental indexes](algorithms.md) keep a few answers up to date
across versions, this library answers any question about one version: every call recomputes from
the snapshot, which never changes. On 22 functions measured against NetworkX 3.7 on the same
graphs it returned the same results 3.1–152× faster
([performance](performance.md#algorithm-library-against-networkx-03)). Code that calls NetworkX itself
can run on Chronograph as it is: that is the [NetworkX backend](networkx.md). The parameters, defaults and
return types are in the API reference of
[algorithms](https://yoichiozaki.github.io/chronograph/docs/reference/algorithms.html) and
[generators](https://yoichiozaki.github.io/chronograph/docs/reference/generators.html). NetworKit
and igraph are faster at many of these on one graph
([measured](alternatives.md#one-graph-that-does-not-change)); what they do not give are
[exact and repeatable results](alternatives.md#exact-and-repeatable-results) for every version.

```python
import chronograph as cg
from chronograph import algorithms as alg
from chronograph import generators as gen

club = gen.karate_club_graph()                      # Zachary's karate club, 34 nodes
assert alg.diameter(club) == 5
bc = alg.betweenness_centrality(club)
assert max(bc, key=bc.get) == "0"                   # Mr. Hi brokers the most shortest paths
parts = alg.greedy_modularity_communities(club)
assert len(parts) == 3 and alg.is_partition(club, parts)
assert alg.is_planar(club) is False
width, bags, tree = alg.treewidth_min_fill_in(club)
assert width >= alg.clique_number(club) - 1
```

## Conventions

- **Input.** A `Snapshot` and node IDs as `str`. Functions that take two graphs (isomorphism,
  set operators, products) accept snapshots of any lineage.
- **Determinism.** Nodes and neighbors are processed in UTF-8 byte order of their IDs and ties are
  broken by ID, so results never depend on insertion order, hashing or the process. Floats, and
  the orders and choices that follow from them, have the same bits on every platform, WebAssembly
  included: exponentials, logarithms, cube roots, sines and cosines are the library's own,
  because those of the platforms round differently. Randomized methods take a `seed` (default 0)
  and return the same result everywhere as well — but not the result NetworkX draws for the same
  seed.
- **Weights** are the nonnegative integer edge weights. Functions built on path lengths
  (distances, closeness, betweenness, shortest paths, TSP, Kamada–Kawai) use them as costs by
  default (`weighted=True`; `False` counts hops); `steiner_tree` has no `weighted` option and
  always uses them as costs. Functions that use weights as strengths (eigenvector, Katz, HITS,
  clustering, modularity and communities, cut measures, spectra, walks, classification) default
  to `weighted=False`, except `stoer_wagner` (`weighted=True`; `False` counts edges);
  `edge_connectivity` and `minimum_edge_cut` always count edges. The maximum-flow functions
  (`maximum_flow`, `minimum_cut`, their `_value` forms and `gomory_hu_tree`) use weights as
  capacities, while `min_cost_flow` uses them as unit costs and takes capacities from its
  `capacity` mapping (unbounded by default). Distances are exact integers. The functions under
  [fractional and negative costs](#fractional-and-negative-costs) read real-valued costs from an
  edge attribute instead.
- **Degrees** count edge ends: an undirected self-loop adds 2; a directed degree is in-degree
  plus out-degree.
- **Multigraphs** ([semantics](semantics.md#multigraphs)) are read through their projection: one
  edge per connected pair, weighted by the smallest parallel weight, so path-based results equal
  NetworkX's on a `MultiGraph` and structural ones ignore multiplicity (degrees count connected
  neighbors, not parallel edges). The real-valued cost functions take the cheapest parallel edge,
  and the temporal functions use the contacts of every parallel edge.
- **Results** are plain Python values: dicts keyed by node ID (in ID order), lists, tuples and
  numbers. Node lists are sorted unless the order means something (paths, visit orders, tours),
  and lists of groups are sorted by their sorted members. Functions that build graphs
  (operators, generators, reference graphs, closures) return a new `Snapshot` that starts its
  own lineage.
- **First answers.** `all_simple_paths`, `all_shortest_paths`, `find_cliques` and
  `all_topological_sorts` stop after `limit` answers in lexicographic ID order (`None` for
  all, `0` for none). A path comes before its extensions; a clique's members are sorted.
  The limit bounds answers, not the work needed to find the next one. For `find_cliques`, a limit
  that is not reached costs about as much as none. The Rust path and
  clique functions have `_with_limit` variants; the original functions still return all.
- **Source blocks.** `all_pairs_shortest_path_length`, `all_pairs_shortest_path`,
  `all_pairs_dijkstra_path_length`, `all_pairs_bellman_ford_path_length` and `johnson` take
  `sources` (default `None`: all nodes). Only the selected rows are built, once per distinct
  source in ID order; targets are unrestricted. An empty block gives an empty dict.
  Costs are checked for the whole graph. Bellman–Ford detects negative cycles reachable
  from a selected source; Johnson computes potentials for the whole graph on each call.
  In Rust, append `_rows` to iterate over fallible `(source, row)` results without keeping
  previous rows. A single row must still fit. `floyd_warshall` needs its full matrix.
- **Errors.** `NodeNotFoundError` for unknown IDs, `GraphKindError` for the wrong graph kind,
  `NotConnectedError` (a `ValueError`) when a measure needs a connected graph,
  `ConvergenceError` (a `RuntimeError`) when an iteration does not converge within its budget or an
  exact optimization needs more than `max_pivots` or `max_nodes`, and `InvalidValueError` for invalid parameters or a graph without nodes where the result is
  undefined. Exact exponential algorithms refuse inputs beyond their documented size limit with
  `InvalidValueError` instead of running for hours. Functions that work on a dense matrix (`n^2`
  numbers, 80 GB for 100,000 nodes) raise `LimitExceededError` before they start if the system has no
  memory for it: the [spectral measures](#spectral-measures), communicability and what is made of it,
  resistances and Kemeny's constant, `floyd_warshall`, `simrank_similarity`, tours,
  `number_of_spanning_trees`, `minimum_cycle_basis`, `maximum_independent_set`, and the spring,
  Kamada–Kawai and spectral layouts. So do `non_edges` and link prediction scores for all pairs.
  How much the distances and paths between all pairs take is known only as they are found: these
  functions raise the error before they start if the nodes that reach each other both ways are too
  many already (without a `cutoff` or `sources`), and otherwise before the first row, with all of its paths, that
  there is no memory for. `all_simple_paths`, `all_shortest_paths`, `find_cliques`, `simple_cycles` and
  `all_topological_sorts`, whose lists can grow exponentially, raise it before the first answer that
  there is no memory for. Graph products, `line_graph`, `complement` and the generators estimate the
  graph that they make from its numbers of nodes and edges, and raise it before they build one that
  does not fit. The estimate is a low one, and another thread can take the memory in between. Some systems promise more memory than they have, by a page file that grows
  or as macOS does, so look at `n` yourself before you call them.
- **Versions.** Every function computes on one snapshot. To follow versions, use the incremental
  indexes: `sssp`, `connectivity`, `strong_components`, `triangles`, `core_numbers`, `max_flow`,
  `spanning_forest` (the forest of `minimum_spanning_forest`), `dominators` and, for any node-local
  measure, `local_index`, whose values always equal a fresh computation.
  `pagerank_index` follows the scores of the batch `chronograph.pagerank` (uniform teleport,
  dangling nodes spread evenly, weights ignored) approximately: by residual push, within an L1
  distance of `tolerance` from the exact scores, reported as `error_bound`
  ([semantics](semantics.md#incremental-pagerank-and-local-measures)).
- **Cost.** The first call on a snapshot builds a compressed adjacency view in ID order
  (`O(n log n + m)` time, `O((n + m) log n)` on a version that uses few of its lineage's IDs;
  about 32 to 44 bytes per node and 24 per edge kept, and more on a version that uses few of those
  IDs), cached in the snapshot and freed with it
  ([semantics](semantics.md#algorithm-library-cache)). [A few functions](#compressed-adjacency-rust)
  that the package also has outside of this module do without the view. Native work runs without the GIL, except for
  a search that calls a Python [heuristic](#heuristic-estimates), and Ctrl+C
  or a [`cancellation`](python-api.md#stopping-long-calls) with a timeout stops it.
- **Threads.** Closeness, harmonic and betweenness centralities (and the edge betweenness behind
  `girvan_newman`) split their sources into 16 fixed chunks that run on several threads for large
  inputs and are combined in order, and `multicommodity_flow` does the same with the searches from
  the sources of its commodities, so results are bit-identical whatever the thread count. Set
  `CHRONOGRAPH_NUM_THREADS` to a positive integer (read once per process) to cap the threads, for
  example `1` in process pools; the default cap is the number of available hardware threads.
  Every other function runs on the calling thread.

Notation below: `n` nodes, `m` edges, `k` the size of a chosen subset, `Δ` the maximum degree.

## Traversal

| Function | Method | Cost |
|---|---|---|
| `bfs`, `dfs` | Versioned-API traversals (also `chronograph.bfs`/`dfs`) on the persistent adjacency, not the compressed view | `O(n h + m)` ([marks and trie walks](algorithms.md#traversals)) |
| `bfs_edges`, `bfs_layers`, `bfs_predecessors`, `bfs_successors` | Breadth-first search with NetworkX's `depth_limit`, `reverse` and multi-source semantics | `O(n + m)` |
| `dfs_edges`, `dfs_preorder_nodes`, `dfs_postorder_nodes`, `dfs_predecessors`, `dfs_successors` | Iterative depth-first search (NetworkX depth semantics: a start node is always expanded, so `depth_limit=0` gives what 1 gives) | `O(n + m)` |
| `descendants`, `ancestors`, `has_path`, `node_connected_component` | Reachability | `O(n + m)` |

## Shortest paths

| Function | Method | Cost |
|---|---|---|
| `shortest_path`, `shortest_path_length` | Dijkstra on a binary heap with a push per strict improvement (`weighted=False`: BFS), early exit at the target. A weighted `shortest_path` reads the [persistent adjacency](#compressed-adjacency-rust) | `O((n + m) log n)`; BFS `O(n + m)` |
| `single_source_shortest_path_length`, `single_target_shortest_path_length`, `multi_source_shortest_path_length` | One search, with `cutoff` | `O((n + m) log n)`; BFS `O(n + m)` |
| `single_source_shortest_path` | One search, then every path built from the tree | the search + the total path length `L` (`Θ(n^2)` on a path graph) |
| `bidirectional_dijkstra` | Bidirectional Dijkstra | `O((n + m) log n)` |
| `astar_path`, `astar_path_length` | A* with a Python heuristic (called at most once per node; the search keeps the GIL) | `n` heuristic calls and, with a [consistent](#heuristic-estimates) estimate, `O((n + m) log n)`; exponential in the worst case with one that is only admissible |
| `all_pairs_shortest_path_length`, `all_pairs_shortest_path` | One search per source; the path form builds every path | `O(n (n + m) log n)`; paths add their total length (`Θ(n^3)` on a path graph) |
| `floyd_warshall` | Floyd–Warshall | `O(n^3)` |
| `all_shortest_paths` | All equal-cost simple paths, forwards through tight arcs after a reverse search from the target (zero-cost arcs can make them cyclic); a successor is taken only if the target stays reachable without revisiting the path, as a reachability search kept while it stays valid shows | one shortest-path search plus at most `O(n + m)` per node of each path |
| `k_shortest_paths` | Yen's algorithm (loopless): one search per node of each path but the last | `O(k n (n + m) log n)`, plus `O(k^2 n)` to compare the paths; a search through cycles of zero-weight arcs can take `O(n (n + m))` |
| `voronoi_cells` | Multi-source Dijkstra, ties to the smaller center | `O((n + m) log n)` |
| `path_weight` | Total weight of a given path | `O(len · log Δ)` |

### Heuristic estimates

The path that `astar_path` finds is a shortest one if the estimate is *admissible*: never above the
true remaining cost. The bound on its work needs a *consistent* estimate, one that falls along every
edge by no more than the weight (`h(u) <= weight(u, v) + h(v)`), as straight-line distances and
lower bounds from landmarks do. Then every node is expanded once. Otherwise the search may expand
a node on a detour first, and must expand it again when a cheaper way to it turns up, together
with everything behind it: exponentially often in the worst case. The largest of several
consistent estimates is consistent.

```python
shortcut = cg.from_edges([("s", "a", 1), ("s", "b", 3), ("a", "b", 1), ("b", "t", 3)])
estimate = {"a": 4}                                            # exact at a, but 0 at b
path = alg.astar_path(shortcut, "s", "t", lambda node, target: estimate.get(node, 0))
assert path == ["s", "a", "b", "t"]                            # b was expanded twice
```

## Fractional and negative costs

The functions above use the exact integer weights. These read each edge's cost from an
[attribute](semantics.md#attributes) instead (`weight="weight"` by default; an edge without it
costs its integer weight), so costs may be fractional or negative. Costs are `int` or `float`
attributes (`+inf` makes an edge impassable for paths, while a spanning forest takes such an edge
where no other joins two parts; `NaN`, `-inf` and other values raise `InvalidValueError`), results are floats summed along each path, and ties are broken by ID. A
negative undirected edge is a negative cycle, as in NetworkX; a cycle of negative total cost
raises `NegativeCycleError` (with `.cycle`) where shortest paths become undefined.

An `int` keeps all of its 64 bits, also beyond `2**53`, where floats skip integers. Whole numbers
along a path are added exactly and the sum becomes a float once; other costs add up as floats, as
in Python. Bellman–Ford and Johnson compare path costs exactly, whatever the mixture, so a
reachable cycle is negative exactly when its costs add up to less than zero, even where float
sums would round the difference away (NetworkX's float comparisons miss such cycles). Dijkstra
does so, too, if the whole numbers along a path can add up to more than `2**53`, that is if the
largest one times the number of nodes does; otherwise it compares float sums, which hold every
sum of whole numbers. The spanning forests compare the costs of the edges exactly. A cost whose
sum leaves the `float` range raises `LimitExceededError` where it is reported (a sum with a
fraction also if only a part of it does); the path functions still return such a path.

`cutoff` is the highest cost of a path, itself included. An `int` is compared as it is, not as the
nearest float, and so is any object with `__index__`, such as NumPy's integers. As in NetworkX, the
sources are in the result with cost 0 whatever the `cutoff`, also with a negative one.

| Function | Method | Cost |
|---|---|---|
| `dijkstra_path`, `dijkstra_path_length`, `single_source_dijkstra`, `single_source_dijkstra_path_length`, `multi_source_dijkstra_path_length` | Dijkstra on nonnegative costs (a negative one raises `InvalidValueError`), with `cutoff` | `O((n + m) log n)`; the paths of `single_source_dijkstra` add their total length (`Θ(n^2)` on a path graph) |
| `all_pairs_dijkstra_path_length` | Dijkstra from every node | `O(n (n + m) log n)` |
| `bellman_ford_path`, `bellman_ford_path_length`, `single_source_bellman_ford`, `single_source_bellman_ford_path_length` | Bellman–Ford in rounds over the improved nodes on exact costs; after round `n` the predecessor graph yields the negative cycle | `O(n m)` worst case; the paths of `single_source_bellman_ford` add their total length |
| `all_pairs_bellman_ford_path_length` | Bellman–Ford from every node | `O(n² m)` worst case |
| `negative_edge_cycle`, `find_negative_cycle` | Bellman–Ford from every node at once, or from `source`; the cycle starts at its smallest ID | `O(n m)` worst case |
| `johnson` | Johnson: Bellman–Ford potentials, then Dijkstra on the reweighted costs, all in exact arithmetic | `O(n m + n (n + m) log n)`; the paths add their total length (`Θ(n^3)` on a path graph) |
| `minimum_spanning_edges`, `maximum_spanning_edges` | Kruskal on the costs, ties by `(u, v)` | `O(m log m)` |

```python
from chronograph import algorithms as alg

g = cg.Graph(directed=True)
g.add_nodes(["a", "b", "c", "d"])
g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1), ("c", "d", 1)])
g.update_edge_attrs("a", "b", {"cost": 0.5})
g.update_edge_attrs("b", "c", {"cost": -0.25})                 # a credit
s = g.commit("costs")
assert alg.bellman_ford_path(s, "a", "d", weight="cost") == ["a", "b", "c", "d"]
assert alg.bellman_ford_path_length(s, "a", "d", weight="cost") == 1.25
g.add_edge("c", "a", 1, {"cost": -0.5})
try:
    alg.single_source_bellman_ford(g.commit("loop"), "a", weight="cost")
    raise AssertionError("expected NegativeCycleError")
except cg.NegativeCycleError as exc:
    assert exc.cycle == ["a", "b", "c", "a"]
ring = cg.Graph(directed=True)
ring.add_nodes(["x", "y"])
ring.add_edge("x", "y", 1, {"cost": 2**53})
ring.add_edge("y", "x", 1, {"cost": -(2**53) - 1})             # as a float: -(2**53)
assert alg.negative_edge_cycle(ring.commit("off by one"), weight="cost")
```

## Temporal paths and time windows

These functions treat the graph as a temporal network. An edge's **contacts** come from its
`time` attribute — a number, or a list of numbers for repeated contacts — and an optional
`duration` attribute (one number for all contacts or a list of the same length; default 0). A
contact leaves its tail at `t` and reaches its head at `t + duration`; an undirected edge's
contacts work both ways, and edges without `time` have none. A **temporal path** uses contacts in
time order, each departing no earlier than the previous one arrives (zero-duration contacts may
chain at one instant), within `[start, end]`: departures at or after `start`, arrivals at or
before `end`. Times stay exact `int`s when every time, duration and bound is an `int` (64-bit),
and become `float`s otherwise; an arrival, elapsed time or total duration beyond that range
(including float overflow to infinity) raises `LimitExceededError`. The path algorithms are the
one-pass methods of Wu et al., "Path Problems in Temporal Graphs" (PVLDB 2014), verified against
brute-force enumeration of journeys.

| Function | Method | Cost |
|---|---|---|
| `earliest_arrival_times`, `earliest_arrival_path` | One pass over the contacts in time order; the path as `(u, v, departure)` contacts | `O(n + c log c)` for `c` contacts |
| `earliest_arrival_legs` | The same path as `(u, v, key, position, departure, arrival)` contacts: the key of the parallel edge (`None` unless in a multigraph) and which of its times it was, from 0; of contacts that agree in all else, the first by key and position | the same |
| `latest_departure_times` | One reverse pass towards a target | `O(n + c log c)` |
| `fastest_temporal_durations` | Shortest duration (arrival minus departure), non-dominated `(start, arrival)` pairs per node | `O(n + (c + r)(log c + d))` |
| `shortest_temporal_distances` | Smallest total duration, or with `hops=True` fewest contacts; non-dominated `(arrival, distance)` pairs | `O(n + (c + r)(log c + d))` |
| `time_window` | The graph of the contacts with `start <= time < end` (a new lineage). Ints and floats compare by value, as in Python, so contacts at one instant are in the same windows | `O(n log n + m log m + c)` for `c` contacts, plus copying the kept attributes |

`d` is the maximum number of non-dominated pairs kept per node. `r` counts extra contact visits
within the same instant. A contact is revisited only when an instantaneous contact improves the
node it leaves (enters, for latest departures). Improvements before its next visit share that
visit. A chain needs only linearly many visits, but even with `d = 1` a better pair can replace
the current one between visits.

```python
flights = cg.Graph(directed=True)                       # minutes since midnight
flights.add_nodes(["CTS", "FUK", "HND", "ITM"])
flights.add_edge("HND", "ITM", 1, {"time": [480, 780], "duration": 70})
flights.add_edge("ITM", "FUK", 1, {"time": [600, 900], "duration": 75})
flights.add_edge("HND", "FUK", 1, {"time": 840, "duration": 120})
flights.add_edge("CTS", "HND", 1, {"time": 420, "duration": 95})
day = flights.commit("timetable")
assert alg.earliest_arrival_times(day, "HND", 480) == {"FUK": 675, "HND": 480, "ITM": 550}
assert alg.earliest_arrival_path(day, "HND", "FUK", 480) == [("HND", "ITM", 480), ("ITM", "FUK", 600)]
# No parallel edges (None), the second of the times (1), and when the flight lands.
assert alg.earliest_arrival_legs(day, "HND", "ITM", 490) == [("HND", "ITM", None, 1, 780, 850)]
assert alg.fastest_temporal_durations(day, "HND") == {"FUK": 120, "HND": 0, "ITM": 70}
assert alg.latest_departure_times(day, "FUK", 1000) == {"CTS": 420, "FUK": 1000, "HND": 840, "ITM": 900}
morning = alg.time_window(day, 0, 720)
assert [(u, v) for u, v, _ in morning.edges()] == [("CTS", "HND"), ("HND", "ITM"), ("ITM", "FUK")]
assert morning.edge_attr("HND", "ITM", "time") == [480]
```

## Distances

| Function | Method | Cost |
|---|---|---|
| `eccentricity`, `diameter`, `radius`, `center`, `periphery` | Takes–Kosters bounding on undirected graphs (exact), all-pairs otherwise; the eccentricity of one given node takes one search from it and needs only that node to reach every other | `O(n (n + m) log n)` worst case, usually far fewer searches; `O((n + m) log n)` for one node |
| `barycenter`, `average_shortest_path_length`, `wiener_index` | All pairs, with exact sums of any size; only a Wiener index that does not fit 128 bits itself raises `LimitExceededError` | `O(n (n + m) log n)` |
| `efficiency`, `global_efficiency`, `local_efficiency` | Inverse distances (hops) | `O(n m)`, local: `O(Σ d(v) m)` |
| `neighborhood_function`, `effective_diameter` | Exact BFS from every node, or HyperANF (HyperLogLog counters, seeded) | exact `O(n m)`; HyperANF `O(2^log2m · m · diameter)` |
| `resistance_distance`, `effective_graph_resistance` | Gaussian elimination of the grounded Laplacian without subtractions (the star-mesh transform), so results keep a small relative error at any weight scale | `O(n^3)` |
| `kemeny_constant` | `Σ d(u) d(v) R(u, v) / Σ d(v)` over the pairs of nodes, with the total weights `d` and the resistance distances `R` for the weights as conductances, from the same elimination. An eigenvalue formula would subtract from 1 what rounding cannot tell from 1 when the walk seldom leaves a node or a group | `O(n^3)` |

HyperANF reports the running maximum of the estimated pair counts: changing estimators must
not undo a reachable pair. `effective_diameter` interpolates on that same sequence.

## Components and connectivity

| Function | Method | Cost |
|---|---|---|
| `connected_components`, `number_connected_components`, `is_connected` | Undirected components | `O(n + m)` |
| `weakly_connected_components`, `number_weakly_connected_components`, `is_weakly_connected` | Directed graphs as undirected | `O(n + m)` |
| `strongly_connected_components`, `number_strongly_connected_components`, `is_strongly_connected`, `condensation` | Iterative Tarjan | `O(n + m)` |
| `attracting_components`, `number_attracting_components`, `is_attracting_component`, `is_semiconnected` | On the condensation | `O(n + m)` |
| `biconnected_components`, `biconnected_component_edges`, `is_biconnected`, `articulation_points`, `bridges` | Iterative Hopcroft–Tarjan | `O(n + m)` for the search; add `O(m log n)` to sort the biconnected node or edge lists |
| `isolates`, `is_isolate`, `number_of_isolates` | Degree scan | `O(n)` |
| `edge_connectivity`, `minimum_edge_cut` | Unit-capacity flows from one node to every other (`n - 1`; `n` around a cycle of all nodes if directed), or one flow between `s` and `t` | `O(n · maxflow)` |
| `node_connectivity`, `minimum_node_cut` | Flows on the split network: Esfahanian–Hakimi (`n - 1 - δ + δ(δ - 1)/2` pairs for the minimum degree `δ`, at most `2n + δ^2/4` on directed graphs, where `δ` counts both directions), or one flow between `s` and `t` | `O((n + δ^2) · maxflow)` |

## Centrality

| Function | Method | Cost |
|---|---|---|
| `degree_centrality`, `in_degree_centrality`, `out_degree_centrality` | Degree / `(n - 1)` | `O(n)` |
| `closeness_centrality`, `harmonic_centrality` | Wasserman–Faust closeness (incoming distances, as NetworkX), harmonic sums | `O(n (n + m) log n)` |
| `betweenness_centrality`, `edge_betweenness_centrality`, `betweenness_centrality_subset` | Brandes, sources in parallel; `k` + `seed` samples sources (Brandes–Pich) with NetworkX 3.5+ rescaling. Every equal-cost path counts, including those along zero-weight edges between equally distant nodes; only inside a cycle of such edges (every zero-weight undirected edge is one), where counting simple paths is #P-hard, an edge counts just from the endpoint the search settles first. No shortest path returns to its source, so edges into the source are left out before the cycles are looked for | `O(n (n + m) log n)`; unweighted `O(n (n + m))` |
| `eigenvector_centrality`, `katz_centrality`, `hits` | Power iteration as NetworkX's pure-Python versions; `ConvergenceError` past `max_iter` | `O(iterations · m)` |
| `pagerank` | LDBC Graphalytics PageRank (returns `PageRankResult`) | `O(iterations · m)` |
| `personalized_pagerank` | `networkx.pagerank` (personalization, `nstart`, dangling vectors, weights), same iteration order | `O(iterations · m)` |
| `laplacian_centrality`, `voterank` | Laplacian energy drop; VoteRank spreaders | `O(Σ d(v)^2)`, `O(k m)` |
| `subgraph_centrality`, `estrada_index` | Diagonal of the matrix exponential of the adjacency, component by component as for `communicability`, and its sum (`LimitExceededError` beyond the floating-point range, which takes an eigenvalue above about 709) | `O(n^3 log n)` |
| `communicability`, `communicability_betweenness_centrality` | Matrix exponential of the adjacency by a Taylor polynomial and repeated squaring, adding only nonnegative terms, so even the tiny values between distant nodes keep a small relative error (`LimitExceededError` beyond the floating-point range) | `O(n^3 log n)`; betweenness `O(n + m)` setup plus `O(k^4 log k)` per component of size `k ≥ 3` |

`hits` gives every node `1/n` where no edge has a strength: in a graph without edges, and with
`weighted=True` in one whose weights are all 0.

Katz scores are proportional to `beta`. With `normalized=True` they therefore depend on its sign
alone, and they are computed for `beta = ±1`, to which `tol` then refers.

## Clustering, link prediction and statistics

| Function | Method | Cost |
|---|---|---|
| `triangles`, `clustering`, `average_clustering`, `transitivity`, `square_clustering`, `generalized_degree` | Sorted-adjacency intersections; weighted (geometric mean) and directed clustering as NetworkX | `O(n + Σ d(v)^2)`; weighted undirected clustering adds `O(log(Δ + 1))` per triangle for weight lookups |
| `rich_club_coefficient`, `average_neighbor_degree`, `average_degree_connectivity` | Degree statistics | `O(n + m)` |
| `common_neighbors`, `jaccard_coefficient`, `adamic_adar_index`, `resource_allocation_index`, `preferential_attachment`, `common_neighbor_centrality` | Link prediction scores for given pairs or all non-edges | `O(1 + d(u) + d(v))` per pair after ID lookup or `O(n^2)` non-edge enumeration; Adamic–Adar and resource allocation add `O(log(Δ + 1))` per common neighbor to check for loops; `common_neighbor_centrality` with `alpha < 1` adds one breadth-first search per distinct first node (`O(n + m)` each, `O(n)` memory) |
| `simrank_similarity` | SimRank iteration (one pair, one source's row, one target's column or all; NetworkX ignores a `target` given without `source` and returns all) | `O(iterations · k m)` time and `O(k^2)` memory for the `k` nodes with edges, also for one pair, plus the size of the result |
| `density`, `degree_histogram`, `degree_assortativity_coefficient`, `numeric_assortativity_coefficient`, `attribute_assortativity_coefficient` | Pearson assortativity (NaN when undefined) on exact differences for degrees and for measurements that are all plain Python integers; other measurements are read as floats before subtraction. Labels are counted exactly | `O(n + m)` |
| `overall_reciprocity`, `reciprocity`, `is_regular`, `is_k_regular`, `is_complete`, `is_empty`, `number_of_selfloops`, `nodes_with_selfloops`, `non_edges` | Scans | `O(n + m)` (`non_edges` `O(n^2)`) |

## Directed acyclic graphs

| Function | Method | Cost |
|---|---|---|
| `topological_sort`, `lexicographical_topological_sort`, `topological_generations`, `all_topological_sorts` | Kahn's algorithm with a min-heap for the lexicographically smallest order (`NotAcyclicError` with a cycle); sorted generations; all orders by backtracking, `limit` stops early | `O(m + n log n)`; all orders `O((m + n log n) log n)` for each one returned |
| `is_directed_acyclic_graph`, `dag_longest_path`, `dag_longest_path_length` | FIFO Kahn check; longest paths by dynamic programming in that order | `O(n + m)` |
| `transitive_closure`, `transitive_reduction` | Reachability per node (new snapshots) | `O(n m)` |
| `lowest_common_ancestor`, `all_pairs_lowest_common_ancestor` | Ancestor sets; a batch keeps an endpoint's set until its last use, at most `max(2, 2^24 / n)` sets at once (least recently used out) | `O(n + m)` for validation and per pair; `O(n + 2^24)` scratch in the engine, plus `O(p)` for Python conversion of `p` pairs |
| `is_d_separator`, `is_minimal_d_separator`, `find_minimal_d_separator` | Moralized ancestral graph | `O(n + m)` |
| `markov_blanket` | Parents, children and the children's other parents | After ID lookup, `O(1 + indegree(v))` for a sink; otherwise `O(n + indegree(v) + Σ d(child))` including the scan for sorted output |
| `dominator_tree` | Lengauer–Tarjan with path compression, iterative (versioned API; the index `dominators` keeps it current across versions) | `O(m log n)` |

## Cycles, paths and tours

| Function | Method | Cost |
|---|---|---|
| `find_cycle`, `girth` | DFS; BFS from every node | `O(n + m)`; `O(n m)` |
| `simple_cycles` | Johnson's algorithm, or Gupta and Suzumura's bounded search when `length_bound` is below `n` (as NetworkX), from each node `s` in ID order within the strongly connected component of `s` (its biconnected blocks if undirected) among the nodes not before `s`, so acyclic regions are never explored; `limit` stops early | `O((n + m)(c + 1))` for `c` cycles; bounded by `k`: `O((c + n)(k - 1) d^k)` for average degree `d` |
| `cycle_basis`, `minimum_cycle_basis` | Paton (exact NetworkX port); de Pina with lifted-graph searches and bit-vector witnesses | `O(n m)`; for rank `r = m - n + number of components`, `O(n + m log n + r n (n + m log n) + r² ⌈m/64⌉)` including witness updates |
| `is_eulerian`, `is_semieulerian`, `has_eulerian_path`, `eulerian_circuit`, `eulerian_path` | Hierholzer | `O(n + m)` |
| `all_simple_paths`, `is_simple_path` | Iterative DFS with `cutoff` (NetworkX ≥ 3.4 semantics), continuing only through neighbors from which a target off the path is within the remaining edges, as a reachability search kept while it stays valid shows | at most `O(n + m)` per node of each path |
| `hamiltonian_path`, `hamiltonian_cycle` | Exact dynamic programming over subsets; at most 22 nodes | `O(2^n n^2)` bit operations (`n (n - 1) 2^(n - 2)` extensions on a complete graph), `4 · 2^n` bytes |
| `feedback_arc_set` | Eades–Lin–Smyth ordering, or exact (minimum) by subset DP per strongly connected component of at most 20 nodes | `O(n + m)` per pass; exact `O(2^k k^2)` |
| `traveling_salesman_problem` | Tour over chosen nodes on the metric closure, expanded into paths; `method`: `christofides`, `greedy`, `two_opt` (2-opt + relocation of single nodes, also of the first one, until no move helps; `O(1)` move pricing), `simulated_annealing`, `threshold_accepting` (seeded), `exact` (Held–Karp, ≤ 16 nodes) | closure `O(k (n + m) log n)` + method |
| `christofides`, `greedy_tsp` | On a complete graph's weights, as NetworkX | `O(n^3)`, `O(n^2)` |
| `is_tournament`, `tournament_hamiltonian_path`, `score_sequence` | Tournament checks; insertion Hamiltonian path | `O(n^2)` |

## Trees, chordal graphs and decompositions

| Function | Method | Cost |
|---|---|---|
| `minimum_spanning_forest`, `maximum_spanning_forest` | Kruskal (unique by ID tie-breaking); the incremental index `spanning_forest` keeps the minimum one current across versions ([semantics](semantics.md#analytics-indexes)) | `O(m log m)` |
| `is_tree`, `is_forest`, `is_arborescence`, `is_branching` | Counts and reachability | `O(n + m)` |
| `number_of_spanning_trees` | Matrix-tree theorem: exactly 0 without a spanning tree (arborescence), else the exact determinant, weighted or not, from its remainders modulo as many primes of 62 bits as an estimate without subtractions asks for, rounded to a float once (`LimitExceededError` beyond the float range) | `O(p n^3)` for `p` primes, at most 17 |
| `minimum_spanning_arborescence`, `maximum_spanning_arborescence`, `maximum_branching` | Chu–Liu/Edmonds (iterative contraction). The best over all roots, `InvalidValueError` if no node reaches all; with `root`, the best arborescence from that node, `NotConnectedError` if it does not reach every node, and the heaviest branching in which no edge enters it, which need not reach every node | `O(n m)` |
| `steiner_tree` | Mehlhorn or Kou approximation | `O((n + m) log n)` / `O(k (n + m) log n)` |
| `is_chordal`, `chordal_graph_cliques`, `chordal_graph_treewidth` | Maximum cardinality search and the Tarjan–Yannakakis test | `O(n + m log n)` |
| `complete_to_chordal_graph` | MCS-M minimal triangulation (minimax path searches) | `O(n m log n)` |
| `treewidth_min_degree`, `treewidth_min_fill_in`, `treewidth_exact` | Elimination heuristics building `(width, bags, tree_edges)` as NetworkX's `treewidth_decomp`; exact by subset DP for components of at most 20 nodes, whose decompositions are joined at the first bag | heuristics `O(n · Δ^2)` per step; exact `O(2^k k^2)` per component of `k` nodes and `O(n + m)` around them |

## Matchings, covers and assignment

| Function | Method | Cost |
|---|---|---|
| `max_weight_matching`, `min_weight_matching` | Galil's blossom algorithm (iterative port of Van Rantwijk's), `maxcardinality` | `O(n^3)` |
| `maximal_matching`, `is_matching`, `is_maximal_matching`, `is_perfect_matching` | Greedy and checks | `O(n + m)` |
| `min_edge_cover` | Maximum-cardinality matching (the blossom algorithm), plus the edge to its smallest neighbor for every node it leaves uncovered | `O(n^3)` |
| `is_bipartite`, `bipartite_color`, `is_bipartite_node_set`, `bipartite_sets`, `bipartite_density` | Two-coloring | `O(n + m)` |
| `bipartite_projected_graph` | Shared neighbors counted per node of `nodes` (a new snapshot) | `O(Σ d(x)^2 + p log p)` over the other side's nodes `x`, for `p` projected edges (a star projects to a clique) |
| `hopcroft_karp_matching`, `bipartite_vertex_cover`, `minimum_weight_full_matching` | Hopcroft–Karp; König's theorem; successive shortest paths with potentials | `O(m √n)`; `O(n m log n)` |
| `linear_sum_assignment` | Hungarian algorithm on a matrix of floats (SciPy's interface). Totals are compared exactly, as integers that count the lowest bit of any cost, so small costs next to large ones decide as they should; SciPy adds floats | `O(r^2 c)` |
| `maximal_independent_set`, `maximum_independent_set`, `minimum_vertex_cover`, `approximate_vertex_cover`, `is_vertex_cover`, `is_independent_set` | Seeded greedy; exact via the complement's maximum clique; local-ratio 2-approximation | exact: exponential |
| `dominating_set`, `approximate_dominating_set`, `is_dominating_set` | Greedy; NetworkX 3.7's greedy set cover | `O(n m)` |

## Cliques, coloring and cohesive subgraphs

| Function | Method | Cost |
|---|---|---|
| `find_cliques`, `node_clique_number` | Iterative Bron–Kerbosch with Tomita pivoting over a degeneracy order; `find_cliques` with a limit stops this search after one clique more than that; only then it branches in ID order, and asks a search with pivots about branches in which it finds nothing for long | `O(3^{n/3})` worst case with pivoting; also with a limit: the time until the first answers in ID order has no better bound |
| `max_clique`, `clique_number` | Branch and bound with coloring bounds | exponential worst case |
| `max_weight_clique` | NetworkX's branch and bound with greedy independent-set bounds | exponential worst case |
| `greedy_color`, `is_proper_coloring` | Greedy with NetworkX's strategies (largest first, smallest last, DSatur, independent set, connected sequential, random); self-loops are ignored | `O(n + m)`–`O(n^2)`; `independent_set` `O(n^2 + k m)` for `k` sets, on a complete graph `O(n^2)` |
| `chromatic_number`, `optimal_coloring` | DSatur branch and bound; self-loops are ignored | exponential worst case |
| `chromatic_polynomial`, `tutte_polynomial` | Deletion–contraction with loops and bridges factored out, on each block (biconnected component) separately, the block polynomials multiplied; a graph with a self-loop has no proper coloring here and the chromatic polynomial `[0]`, while the coloring functions above ignore self-loops; exact integer coefficients (`LimitExceededError` if a coefficient does not fit 128 bits) | `O(Σ_B τ_B m_B log m_B)` for the blocks `B`, with `τ_B ≤ C(m_B, n_B − 1)` spanning trees, plus `O(n (n + m) (r + 1)² log(n + m))` for the products, `r = m − n + c` |
| `core_number`, `k_core`, `k_shell`, `k_crust`, `k_corona`, `onion_layers` | Batagelj–Zaveršnik peeling | `O(n + m)` |
| `truss_numbers`, `k_truss` | Triangle-support peeling; triangles found by probing the smaller endpoint row in the larger; `k_truss` takes `k ≥ 2` | `O(m^{1.5} log m)` |
| `densest_subgraph` | Charikar's peeling and Greedy++ iterations | `O(iterations · m log n)` |

## Flows and cuts

| Function | Method | Cost |
|---|---|---|
| `maximum_flow`, `maximum_flow_value`, `minimum_cut`, `minimum_cut_value` | Dinic (iterative); the weights are the exact integer capacities | `O(n^2 m)` |
| `maximum_flow_minimum_cut` | `(value, flows, partition)`: the results of `maximum_flow` and `minimum_cut` from one computation | `O(n^2 m)` |
| `stoer_wagner`, `gomory_hu_tree` | Stoer–Wagner global minimum cut (`weighted=True` by default); Gusfield's cut tree on the weights as capacities (with the swap step) | `O(n (n + m) log n)`; `n - 1` flows |
| `min_cost_flow` | Successive shortest paths with potentials; the weights are unit costs, capacities come from the `capacity` mapping (default unbounded); exact demands, flows and total cost (`LimitExceededError` when one does not fit 128 bits); every `capacity` key must name an edge, in either orientation if undirected (`NodeNotFoundError`, `EdgeNotFoundError`; `InvalidValueError` for two different capacities of one undirected edge) | `O(F · m log n)` |
| `cut_size`, `volume`, `normalized_cut_size`, `conductance`, `edge_expansion`, `mixing_expansion`, `node_expansion`, `boundary_expansion`, `edge_boundary`, `node_boundary` | Cut measures | `O(n + m)` |

## Linear programs and multicommodity flows

These return exact rationals (`fractions.Fraction`) with a certificate checked in rational
arithmetic before they return, and which `verify` of the result checks again; see
[linear programs](linear-programming.md).

| Function | Method | Cost |
|---|---|---|
| `LinearProgram`, `LinearProgramBasis` | A program to change (`set_cost`, `set_bounds`, `set_integer`, `set_rhs`, `add_variable`, `add_constraint`) and to solve again from the basis of an earlier result ([scenarios](linear-programming.md#scenarios)); variables and constraints can have [names](linear-programming.md#names); the answers are those of `linear_program` | the pivots from that basis to an optimal one, and the exact check |
| `linear_program` | Dual and primal simplex in floating point for a basis, whose exact solution proves the answer or leads to another one; the exact simplex continues where that gets stuck (Bland's rule after degenerate runs); returns a `LinearProgramResult` with duals, Farkas multipliers or an unbounded ray, and with [`rhs_range` and `cost_range`](linear-programming.md#how-far-a-price-holds) on request. With `integers`, [branch and bound](linear-programming.md#integer-programs) on it, with a tree of certificates | simplex pivots on a sparse LU; exact work grows with the size of the numbers. With integers, that for each node, whose number can grow exponentially |
| `multicommodity_flow` | Maximum total, maximum concurrent or minimum-cost flow of several commodities through shared capacities (the weights), by path column generation from the paths of a multiplicative-weights method, with exact pricing at the end; returns a `MulticommodityFlowResult` with edge lengths and potentials as certificate. One commodity gives `maximum_flow_value` exactly. `start` takes the paths of an [earlier result](linear-programming.md#a-flow-from-an-earlier-result) | one master problem and one Dijkstra search per source and round |

## Communities

| Function | Method | Cost |
|---|---|---|
| `modularity`, `partition_quality`, `is_partition` | Newman modularity (Leicht–Newman if directed, `resolution`); coverage and performance. Empty communities are allowed, except in `quotient_graph` | `O(n + m)` |
| `louvain_communities` | Louvain with NetworkX's local moving and aggregation (seeded) | ~`O(m log n)` |
| `leiden_communities` | Leiden: fast local moving, refinement into well-connected subcommunities, aggregation; `metric` CPM (default, as NetworkX) or modularity; every community connected (seeded) | ~`O(m log n)` |
| `greedy_modularity_communities` | Clauset–Newman–Moore with lazy heaps, merge for merge equal to NetworkX (`cutoff`, `best_n`) | `O(m d log n)` |
| `label_propagation_communities`, `asyn_lpa_communities`, `fast_label_propagation_communities`, `label_propagation` | Semi-synchronous (deterministic, equal to NetworkX), asynchronous and fast label propagation (seeded); LDBC CDLP. The first two raise `ConvergenceError` instead of returning labels that are not all most frequent after `10 n + 100` rounds or `100 n + 100` sweeps | `O(iterations · m)` |
| `k_clique_communities`, `girvan_newman`, `kernighan_lin_bisection` | Clique percolation (every maximal clique is enumerated and those of at least `k` nodes are held, unless a greedy coloring with fewer than `k` colors rules them out); edge-betweenness removal hierarchy; Kernighan–Lin with NetworkX's heap tie-breaking | `O(3^{n/3})` cliques in the worst case, also for an empty result, and a comparison of every two held cliques that share a node; `O(m^2 n)`; `O(iterations · m log n)` |

`louvain_communities` and `leiden_communities` accept `max_moves` (0 through `2**32 - 1`;
default `None`, no bound). In Rust use the `_with_max_moves` variants.
Each node that changes community during local moving counts once per move, across all levels.
Visits without a move and Leiden refinement do not count. Exactly that many moves may succeed;
if another is needed, `ConvergenceError.iterations` gives the number made and
`ConvergenceError.best_communities` the communities as they are then, in the form of a result.
They are a partition of the nodes, and Leiden's are connected here too. In Rust,
`louvain_communities_so_far` and `leiden_communities_so_far` return the communities and whether
the search has ended.

A non-finite `resolution` (and Louvain's `threshold`) raises `InvalidValueError` in
`modularity`, `louvain_communities`, `greedy_modularity_communities` and
`leiden_communities`; Leiden also rejects a negative one. With any finite one `modularity` is
finite: it multiplies the product of two shares of the total degree, which is at most 1.

## Isomorphism and hashing

| Function | Method | Cost |
|---|---|---|
| `is_isomorphic`, `find_isomorphism`, `all_isomorphisms` | Color refinement (class by class, all but the largest part of a split class again), then VF2++-style matching order with an explicit stack of cursors (free host nodes of each color in linked lists, no candidate copies: `O(n + m)` space); `weighted` matches weights | refinement and order `O((n + m) log^2 n)`; the search exponential in the worst case, nearly linear when no choice has to be taken back |
| `could_be_isomorphic` | Equal degrees, then triangles, then maximal cliques of the nodes (NetworkX's necessary conditions; only degrees if directed); the cliques are counted without being stored | `O(n + m)` space; the cliques take `O(3^{n/3})` time in the worst case |
| `subgraph_isomorphisms`, `is_subgraph_isomorphic` | Induced (default) or not (monomorphisms); mappings pattern → host | exponential worst case |
| `weisfeiler_lehman_graph_hash`, `weisfeiler_lehman_subgraph_hashes` | Weisfeiler–Lehman with BLAKE2b, identical to NetworkX ≥ 3.5 (node labels, edge weights) | `O(iterations · m log m)` |

## Spectral measures

| Function | Method | Cost |
|---|---|---|
| `laplacian_spectrum` | Star-mesh elimination of the graph without subtractions, then one-sided Jacobi rotations of its factor (dense): exactly 0 for each component, and every other eigenvalue with a small relative error, however different the weights are | `O(n^3)` per sweep, about ten sweeps |
| `adjacency_spectrum` | Householder tridiagonalization + implicit QL (dense); errors relative to the largest eigenvalue | `O(n^3)` |
| `algebraic_connectivity`, `fiedler_vector`, `spectral_ordering` | Second Laplacian eigenpair (normalized optional), as for `laplacian_spectrum` | `O(n^3)` per sweep |

With `weighted=True` an edge of weight 0 adds nothing to the Laplacian, so it connects nothing: the
algebraic connectivity is 0 and `fiedler_vector` raises `NotConnectedError` unless the edges of
positive weight connect the graph, and `spectral_ordering` orders the components that they make.

The Fiedler vector has length 1, and its first nonzero value in ID order is positive. If the
eigenvalue is repeated, as in complete graphs, cycles and grids of equal sides, the vector is the
projection of the first node onto the eigenspace (of the next one if that projection is 0). So
the vector is unique, whatever the solver finds first. `spectral_ordering` sorts by decreasing
value and breaks ties by ID. Values are tied if they follow each other within the rounding errors:
`16 n ε` over the relative gap to the next eigenvalue, at most `1e-8`. This is also the threshold
for a zero coordinate or projection. For a repeated eigenvalue, normalizing the projection
divides the tie tolerance by its length, still capped at `1e-8`. Symmetric nodes, whose
values are equal, are therefore in ID order.

```python
kite = cg.from_edges([("0", "1"), ("1", "3"), ("1", "4"), ("2", "3"), ("2", "4")], directed=False)
assert alg.spectral_ordering(kite) == ["0", "1", "3", "4", "2"]     # 3 and 4 have the same neighbors
w = 2**60                                                          # two heavy pairs, one light edge
pairs = cg.from_edges([("a", "b", w), ("b", "c", 1), ("c", "d", w)], directed=False)
assert abs(alg.algebraic_connectivity(pairs, weighted=True) - 1) < 1e-15
```

## Social networks and classification

| Function | Method | Cost |
|---|---|---|
| `triadic_census` | Batagelj–Mrvar census (16 MAN types), marking arc directions for each adjacent pair | `O(n + m Δ)` |
| `constraint`, `local_constraint`, `effective_size` | Burt's structural holes (Borgatti's form for unweighted undirected graphs) | `O(Σ d(v)^2 log Δ)` |
| `harmonic_function`, `local_and_global_consistency` | Label spreading as NetworkX's node classification (any hashable labels; of equal ones such as `1` and `True`, the one of the smallest node ID is returned). `harmonic_function` keeps the given labels from the first round on; with `max_iter=0` both give every node the first class | `O(max_iter · m · classes)` |

## Walks and local clustering

| Function | Method | Cost |
|---|---|---|
| `random_walks`, `node2vec_walks` | Uniform or weighted walks (DeepWalk); node2vec's `p`/`q` second-order bias, recomputed over the current node's neighbors at every step (seeded) | `O(n + m + walks · length · log Δ)`; node2vec `O(n + m + walks · length · Δ log Δ)` |
| `approximate_personalized_pagerank` | Andersen–Chung–Lang push on the lazy walk; residual below `epsilon · d(v)`; `alpha` in `(0, 1]` with `1 - alpha` rounding below 1 (`LimitExceededError` if it takes more than `2**32` pushes, at once where that is certain) | at most `1 / (epsilon · alpha)` pushes, on a small graph about `n ln(1 / epsilon) / alpha` |
| `sweep_cut`, `pagerank_nibble` | Best-conductance prefix in decreasing order of positive scores; PageRank-Nibble uses the push above, then sweeps by degree-normalized score | For `k` positive scores, expected `O(Σ d(v) + k log k)` over those nodes after ID lookup (`O(log n)` per supplied score). Add `O(n + m)` for weighted volume or Nibble's walk and degree setup |

In exact arithmetic the push scores are lower bounds. Floating-point rounding can put a score
slightly above its exact value even for tiny `epsilon`; no score exceeds 1.

## Planarity and layouts

| Function | Method | Cost |
|---|---|---|
| `is_planar`, `check_planarity` | Left-right planarity (port of NetworkX's non-recursive `LRPlanarity`): clockwise embedding equal to NetworkX's `get_data()`, or a Kuratowski subgraph equal to NetworkX's `get_counterexample` | `O(n + m)`; counterexample `O(m (n + m))` |
| `circular_layout`, `shell_layout`, `random_layout`, `bipartite_layout`, `multipartite_layout`, `spiral_layout` | NetworkX's closed forms and `rescale_layout` | `O(n)` |
| `spring_layout` | Fruchterman–Reingold (dense, seeded); in a directed graph each node is pulled along its outgoing arcs, as NetworkX's adjacency rows do | `O(iterations · n^2)` |
| `kamada_kawai_layout` | Kamada–Kawai energy minimized by stress majorization. Nodes at distance zero of each other (joined by edges of weight 0) share one position, which `weighted=False` avoids; the arcs of a directed graph count both ways, of two opposite ones the one of the smaller weight | `O(n (n + m) log n + iterations · n^2)` |
| `spectral_layout` | Second and third Laplacian eigenvectors (chosen as the Fiedler vector); in a disconnected graph they separate the components | `O(n^3)` per sweep |

Every coordinate returned is a finite number, up to the largest finite `scale`. Parameters that
cannot give one raise `InvalidValueError`. Whatever the graph, these are a `scale`, `center`,
`rotate`, `aspect_ratio`, `resolution` or `k` that is not finite, a `k` that is not positive, a
`NaN` as `threshold`, and with `equidistant` a `resolution` so close to 0 that the spiral's first
angle `resolution + 2 / resolution` overflows. Depending on the graph, they are a `k` that makes
the forces of `spring_layout` overflow, and a `scale` and `center` that together put a node beyond
the floating-point range. Likewise `shell_layout` checks the IDs of its shells and places only
listed nodes on graphs of at most one node too, where NetworkX ignores the shells.

## Operators and rewiring

Operators that keep nodes and edges one for one keep their [attributes](semantics.md#attributes):
`subgraph`, `edge_subgraph`, `ego_graph`, `reverse`, `to_directed` (both arcs of an edge),
`relabel_nodes`, `union`, `disjoint_union` and `compose` (where `b`'s value of a key wins, as
in NetworkX). The others create or merge nodes and edges and return graphs without attributes,
and so do the rewiring functions. A multigraph is read through its projection: its nodes keep
their attributes, its edges do not.

| Function | Method | Cost |
|---|---|---|
| `subgraph`, `edge_subgraph`, `ego_graph`, `complement`, `reverse`, `to_directed`, `to_undirected` | New snapshots | `O(n + m)` (`complement` `O(n^2)`) |
| `union`, `disjoint_union`, `compose`, `intersection`, `difference`, `symmetric_difference` | Set operations on node and edge sets | `O((n + m) log(n + m))` |
| `cartesian_product`, `tensor_product`, `strong_product`, `lexicographic_product`, `line_graph` | Products with `a<separator>b` node IDs; line graphs. Two equal IDs raise `InvalidValueError`: choose another `separator` (one character that is in no node ID is always safe) | output-sized |
| `power` | `k`-th power: a breadth-first search from every node, no farther than `k` hops | the edges at the nodes within `k - 1` hops of every node: `O(n + m)` for `k = 1`, `O(Σ d(v)^2)` for `k = 2` |
| `contracted_nodes`, `quotient_graph`, `relabel_nodes` | Contraction, block graphs, renaming (mapping or callable) | `O(n + m)` |
| `double_edge_swap`, `connected_double_edge_swap`, `directed_edge_swap` | Degree-preserving swaps (connectivity kept by Gkantsidis et al.'s window) | `O(nswap · Δ)` (+ connectivity checks) |
| `random_reference`, `lattice_reference`, `sigma`, `omega` | Maslov–Sneppen and Sporns reference graphs (a graph with fewer than `(n - 1) / 2` edges comes back unchanged: a round makes `floor(2m / (n - 1))` attempts); small-world coefficients | `O(niter · m · (n + m))` |

## Generators

`chronograph.generators` returns new snapshots with nodes `"0"`, `"1"`, ... (except
`grid_2d_graph`'s `"i,j"`, `hypercube_graph`'s bit strings and the named datasets). Sizes are
checked before anything is built: more than `2**32 - 2` nodes, or a graph that there is
no memory for, raises `LimitExceededError` (as in the products, complements and line graphs above).
The classic and the named graphs equal their NetworkX namesakes edge for edge:

- Classic: `empty_graph`, `complete_graph`, `cycle_graph`, `path_graph`, `star_graph`,
  `wheel_graph`, `complete_bipartite_graph`, `complete_multipartite_graph`, `turan_graph`,
  `circulant_graph`, `grid_2d_graph`, `hypercube_graph`, `ladder_graph`,
  `circular_ladder_graph`, `barbell_graph`, `lollipop_graph`, `balanced_tree`, `full_rary_tree`,
  `binomial_tree`, `caveman_graph`, `connected_caveman_graph`.
- Named: `karate_club_graph` (Zachary's weights with `weighted=True`; `karate_club_mr_hi` lists
  Mr. Hi's faction), `florentine_families_graph`, `petersen_graph`, `krackhardt_kite_graph`.
- Random (seeded): `gnp_random_graph` (geometric skipping), `gnm_random_graph`,
  `barabasi_albert_graph`, `powerlaw_cluster_graph`, `watts_strogatz_graph`,
  `newman_watts_strogatz_graph`, `random_regular_graph`, `stochastic_block_model` (geometric
  skipping per block pair), `planted_partition_graph`, `random_geometric_graph` (grid
  buckets), `random_labeled_tree`, `random_tournament`. Geometric skipping and grid buckets find
  the edges in (expected) `O(n + m)`. Building the version then sorts the neighbors of every node.
- Degree sequences: `havel_hakimi_graph` (deterministic, but with
  [other ties](#deliberate-differences-from-networkx) than NetworkX), `is_graphical`
  (Erdős–Gallai in `O(n log n)`).

Domains are those of NetworkX: the offsets of `circulant_graph` may be any integers, also negative ones, `turan_graph`
needs `1 <= r <= n`, `random_regular_graph`
`d < n` (so no graph without nodes) and `random_labeled_tree` at least one node. Two
degenerate sizes differ on purpose: `hypercube_graph(0)` is the single node `"0"` (NetworkX
returns the null graph although `Q_n` has `2**n` nodes), and `full_rary_tree(0, n)` raises
`InvalidValueError` for `n > 1` (NetworkX returns `n` isolated nodes, which are no tree).

```python
grid = gen.grid_2d_graph(3, 4)
assert alg.is_isomorphic(grid, alg.cartesian_product(gen.path_graph(3), gen.path_graph(4)))
a = gen.watts_strogatz_graph(200, 6, 0.1, seed=7)
b = gen.watts_strogatz_graph(200, 6, 0.1, seed=7)
assert a.content_digest() == b.content_digest()                # same seed, same graph
assert alg.sigma(a, niter=2, nrand=2, seed=1) > 1               # a small world
```

## Compressed adjacency (Rust)

Every function above that takes a snapshot runs on a compressed sparse row (CSR) view of it,
except those of the versioned API; `linear_sum_assignment` and the generators take no snapshot.

- `bfs`, `dfs`, a weighted `shortest_path`, `strongly_connected_components`, `topological_sort`,
  `minimum_spanning_forest`, `bridges`, `articulation_points` and `dominator_tree` read the
  persistent adjacency. A single query on a new version so costs no view, but every call fills arrays
  with a value for each node, `O(n + m)` time and memory. Like the index of the view, they do not
  grow with the IDs of a lineage of which the version uses few
  ([scratch arrays](algorithms.md#algorithms-correctness-and-complexity)); each adjacency entry
  then costs a binary search among the `n` nodes.
- `pagerank` and `label_propagation` make arrays of their own in ID order on every call, in the time
  that building the view takes.

The view is built once per snapshot ([cost](semantics.md#algorithm-library-cache)) and cached. Rust
code can read it without copying through
`chronograph_core::algorithms::compressed_adjacency(&snapshot)`: `ids()` (node `i` is the `i`-th
ID in UTF-8 byte order), `node_index(id)`, `out_offsets()`, `out_targets()` and `out_weights()`
for the outgoing arcs, and `in_offsets()`, `in_sources()` and `in_weights()` for the incoming
ones (the same rows for undirected graphs, which list both directions of every edge and a
self-loop once). Neighbor indexes are ascending within each row. This is what the
[GPU kernels](gpu.md) upload, and the form array libraries expect.

## More examples

```python
road = cg.Graph(directed=False)
road.add_nodes(["depot", "a", "b", "c", "d"])
road.add_edges([("depot", "a", 4), ("a", "b", 3), ("b", "c", 2), ("c", "d", 5),
                ("d", "depot", 6), ("depot", "b", 9), ("a", "c", 7)])
net = road.commit("roads")
tour = alg.traveling_salesman_problem(net, method="exact")
assert tour[0] == tour[-1] and alg.path_weight(net, tour) == 20
assert alg.minimum_cut_value(net, "depot", "c") == 14            # the three edges at c
planar, embedding = alg.check_planarity(net)
assert planar and sorted(embedding["depot"]) == ["a", "b", "d"]
walks = alg.random_walks(net, 5, walks_per_node=2, seed=3)
assert all(net.has_edge(x, y) for walk in walks for x, y in zip(walk, walk[1:]))
labels = alg.harmonic_function(gen.barbell_graph(4, 0), {"0": "left", "7": "right"})
assert labels["1"] == "left" and labels["6"] == "right"
# Maximum flows read the weights as capacities, min_cost_flow as unit costs.
supply = cg.from_edges([("s", "a", 1), ("a", "t", 1), ("s", "t", 5)], directed=True)
assert alg.maximum_flow_value(supply, "s", "t") == 6
cost, flow = alg.min_cost_flow(supply, {"s": -2, "t": 2}, {("s", "a"): 1, ("a", "t"): 1})
assert cost == 7 and flow == [("a", "t", 1), ("s", "a", 1), ("s", "t", 1)]
```

## Functions and indexes of the same measure

An [index](semantics.md#analytics-indexes) answers for the versions of one graph what a function
answers for one snapshot. On the inputs below the two differ; elsewhere the values are the same
(scores of PageRank within the tolerances). `tests/python/test_indexes.py` checks every row.

| Function | Index | Input | The function | The index |
|---|---|---|---|---|
| `core_number`, `k_core` | `core_numbers` | a graph with a self-loop | `InvalidValueError` | ignores the loop |
| `core_number`, `k_core` | `core_numbers` | a directed graph | counts the arcs in both directions | `GraphKindError` |
| `average_clustering` | `triangles` | a graph without nodes | `InvalidValueError` | `0.0` |
| `clustering`, `average_clustering` | `triangles` | a directed graph | counts directed triangles | `GraphKindError` |
| `is_connected` | `connectivity` | a graph without nodes | `InvalidValueError` | `component_count` is `0` |
| `weakly_connected_components` | `connectivity` with `weak=True` | an undirected graph | `GraphKindError` | the connected components |
| `strongly_connected_components` | `strong_components` | an undirected graph | the connected components | `GraphKindError` |
| `is_strongly_connected` | `strong_components` | a directed graph without nodes | `InvalidValueError` | `component_count` is `0` |
| `is_directed_acyclic_graph` | `strong_components` | an undirected graph | `False` | `GraphKindError` |
| `pagerank` | `pagerank_index` | `damping=1` or `tolerance=0` | iterates | `InvalidValueError` |
| `pagerank` | `pagerank_index` | too few iterations for the tolerance | the last scores, `converged` is `False` | has no limit to set; the scores are within `error_bound` |

## Deliberate differences from NetworkX

The library follows NetworkX's definitions and, where its implementation is deterministic, its
exact results. It departs from it where NetworkX depends on hash order or randomness, raises on
inputs with a sensible answer, or has a bug. (The [NetworkX backend](networkx.md) does not: it offers
only what gives the results of NetworkX, in the same order.)

- Ties are broken by node ID where NetworkX depends on set or dict iteration order
  (`greedy_tsp`, `tournament_hamiltonian_path`, `treewidth_min_degree`, Girvan–Newman edge
  ties) and seeded methods use the library's own generator.
- `personalized_pagerank` treats nodes missing from `nstart` as 0 (NetworkX raises). Unknown
  nodes in any mapping raise `NodeNotFoundError`.
- `constraint` and `effective_size` ignore self-loops and give NaN only to nodes without
  neighbors (NetworkX's pure-Python path also gives NaN to directed nodes without successors).
- `lattice_reference` compares the ring distances of the edges it creates, as the Brain
  Connectivity Toolbox does (NetworkX compares the pairs `(a, c)` and `(b, d)`).
- `random_reference` and `lattice_reference` count every draw as an attempt, also one whose
  endpoints coincide, so a graph without two disjoint edges (a star, a triangle) comes back
  unchanged (NetworkX draws forever); `sigma` and `omega` raise `InvalidValueError` when their
  clustering denominator is 0 (NetworkX returns NaN or divides by zero).
- `double_edge_swap` and `connected_double_edge_swap` never swap two self-loops `(u, u)` and
  `(x, x)`, which would both become the edge `(u, x)` (NetworkX keeps one and loses an edge).
- Simulated annealing evaluates every move on a copy (NetworkX's in-place moves desynchronize
  the tour and its cost after a rejected move).
- `union` raises on overlapping node sets, `relabel_nodes` raises instead of merging nodes, and
  `intersection`, `difference` and `symmetric_difference` accept different node sets.
- `contracted_nodes` and `to_undirected` keep the smaller weight on collisions; `quotient_graph`
  raises `InvalidValueError` for an empty block, which has no member to name it (NetworkX adds a
  node for it), weighs a directed block arc by the arcs in its own direction and raises `LimitExceededError`
  when a block's total weight exceeds the largest edge weight, `2**64 - 1`.
- `bipartite_density` raises `InvalidValueError` unless `nodes` is one side of a bipartition
  (NetworkX divides by zero for an empty or full side and returns a number for sides that
  contain an edge); `bipartite_vertex_cover` likewise rejects a matching that is not a maximum
  matching of the graph.
- `adamic_adar_index` raises `InvalidValueError` for a pair `(u, u)` when `u` has a neighbor of
  degree 1, whose term `1 / ln(1)` is undefined (NetworkX raises `ZeroDivisionError`).
- `k_corona` counts the neighbors in both directions inside the `k`-core of a directed graph, as
  `core_number` does (NetworkX counts the successors only).
- `partition_quality` leaves self-loops out of the performance, which so stays between 0 and 1
  (NetworkX counts them as edges inside a community and can exceed 1).
- `reciprocity` of a single node without edges is `None`, as in the mapping for several nodes
  (NetworkX raises for the single node).
- `cut_size` without a second set takes the rest of the nodes for directed graphs too (NetworkX
  raises `TypeError`).
- `k_truss` raises `InvalidValueError` for `k < 2` (NetworkX returns the 2-truss).
- `complete_to_chordal_graph` always returns the MCS-M elimination order (NetworkX returns zeros
  for chordal input); `communicability_betweenness_centrality` gives 0, not NaN, to pairs in
  different components; Kamada–Kawai uses stress majorization and the largest distance plus one
  for unreachable pairs.
- `hits` returns uniform scores where no edge has a strength (NetworkX raises).
- `katz_centrality` with `normalized=True` does not depend on the size of `beta` (in NetworkX a
  small one ends the iteration at its first, uniform iterate).
- Assortativity coefficients come from exact differences: two values one float apart at the ends
  of an edge give -1 (NetworkX: 0). Without edges `attribute_assortativity_coefficient` is NaN like
  the others (NetworkX: 0).
- `powerlaw_cluster_graph` gives every node after the first `m` its `m` edges and draws their other
  ends in proportion to the degrees, so that `p=0` is the Barabási–Albert model. NetworkX counts a
  node that a triangle has reached once more when it is drawn: about half of its graphs with `n=40`,
  `m=3` and `p=0.5` miss edges.
- `havel_hakimi_graph` joins the node of largest remaining degree to the next largest ones, and takes
  the smaller number first among equal degrees. NetworkX takes the node that came last to a degree,
  so that both graphs have the degrees asked for but can have other edges, and it numbers only the
  nodes of positive degree: for `[0, 1, 1]` it joins 0 and 1.
- `random_regular_graph` follows the random pairing of edge ends with random switches of edges,
  because the pairing alone prefers some graphs (on 6 nodes with `d=2`, two triangles 31% of the
  time instead of 14%).
- `gnm_random_graph` raises when `m` exceeds the possible edges (NetworkX returns a complete
  graph); `leiden_communities` supports undirected graphs; `greedy_modularity_communities` with
  `weighted=True` returns singletons when every weight is 0, whatever `best_n` (NetworkX
  divides by zero).

## Verification

Each family is tested against an independent oracle in `tests/python/test_alg_*.py`: NetworkX's
pure-Python implementations (never its NumPy/SciPy paths), brute force on small graphs (orderings,
colorings, subsets, permutations), exact rational linear algebra (resistance distances, Kemeny's
constant, spanning trees, assignments, and Laplacian spectra by Sylvester's law of inertia), a
cyclic Jacobi eigen-solver and Taylor-series matrix exponentials (spectra, communicability), proven
error bounds (approximate personalized PageRank) and closed forms (spectra of complete graphs,
cycles and the Petersen graph). The bits of floating-point results are compared with recorded
digests, in the native library and in the WebAssembly module. Rust unit and doc tests cover the
core; `tests/python/test_docs.py` checks that every public function appears on this page. See
[verification](verification.md).
