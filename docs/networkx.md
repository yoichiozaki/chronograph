# NetworkX backend

Code that is written for [NetworkX](https://networkx.org) runs on Chronograph without changes. The package
registers itself as a [backend](https://networkx.org/documentation/stable/reference/backends.html) of the name
`chronograph`: ask for it, and 247 functions of NetworkX run natively. And every version of a Chronograph graph
is a graph for these functions as it is.

```python
import networkx as nx

G = nx.gnp_random_graph(200, 0.05, seed=1)

ranks = nx.pagerank(G, backend="chronograph")        # for one call

with nx.config(backend_priority=["chronograph"]):    # for the calls in a block
    between = nx.betweenness_centrality(G)
    parts = list(nx.connected_components(G))
```

For a whole program, set the variable `NETWORKX_BACKEND_PRIORITY=chronograph` in its environment. For the six functions
that return a graph, such as `minimum_spanning_tree`, NetworkX has [a setting of its own](#settings).

Chronograph and NetworkX in one environment are all it takes. NetworkX 3.6 and 3.7 work, on every Python that Chronograph
supports. Whoever does not ask for the backend gets NetworkX as before: `import networkx` reads the list of the
offered functions, and nothing else of Chronograph is loaded.

## What changes in the results

Nothing. For every function that the backend offers, a call gives what NetworkX gives:

- the same types, and your own nodes: numbers, text, tuples or whatever they are. If you ask for a node by an equal
  object of another type (`1.0` for `1`, an integer of NumPy for an `int`), the result has the one of the graph;
- the same choices. Which of two shortest paths, which component first, which topological order: where NetworkX
  goes through nodes and neighbors in the order in which they were added, the backend does the same;
- the same values. Whole numbers are exact. Floats are the same up to rounding, which is in the last digits unless large
  numbers of both signs cancel each other out;
- the same errors with the same messages, and at the same time: a generator raises when it is asked for its first
  item.

Where NetworkX itself goes by the order of a Python set, there is no order to keep. There the backend has one of its
own, always the same:

- `find_cliques`, `find_cliques_recursive`, `chordal_graph_cliques`, `k_clique_communities` and `simple_cycles`: the
  results, and the nodes in each of them;
- `node_clique_number`: the nodes;
- `generalized_degree`: the counts of a node;
- `transitive_reduction`: the neighbors of a node;
- `condensation`: the nodes of a component in `graph["mapping"]`.

What the backend cannot do in the same way it leaves to NetworkX. With `backend_priority`, NetworkX then runs the
call itself. With `backend="chronograph"`, it raises `NotImplementedError`. The tables below say what that
is, and [the limits](#limits) what goes for all functions. `logging.getLogger("networkx").setLevel("DEBUG")` shows
the reason for every single call.

## Versions as graphs

A `Snapshot` needs no `backend=` and no conversion: give it to a function of NetworkX in the place of a graph.
Its nodes are its IDs in their order, and its weights are the attribute `"weight"` of its edges, as
`cg.to_networkx` would make it.

```python
import chronograph as cg
import networkx as nx

g = cg.Graph(directed=False)
g.add_nodes(["depot", "north", "south", "harbor"])
g.add_edges([("depot", "north", 4), ("depot", "south", 6), ("north", "harbor", 5), ("south", "harbor", 2)])
roads = g.commit("roads", timestamp=100)

assert nx.dijkstra_path(roads, "depot", "harbor") == ["depot", "south", "harbor"]
assert nx.pagerank(roads).keys() == {"depot", "north", "south", "harbor"}
```

So the functions of NetworkX answer for any time and for any branch:

```python
g.remove_edge("south", "harbor")
closed = g.commit("south road closed", timestamp=200)
bridge = roads.branch()
bridge.add_edge("depot", "harbor", 7)

lengths = {
    "as it is": nx.dijkstra_path_length(closed, "depot", "harbor"),
    "before": nx.dijkstra_path_length(closed.as_of(150), "depot", "harbor"),
    "with a bridge": nx.dijkstra_path_length(bridge.commit("a bridge"), "depot", "harbor"),
}
assert lengths == {"as it is": 9, "before": 8, "with a bridge": 7}
```

Attributes of nodes and edges are there by their names: `nx.dijkstra_path(version, u, v, weight="length")`. An
edge attribute with the name `"weight"` beside the weights is ambiguous, and a call that asks for it raises
`NotImplementedError`, or `cg.InvalidValueError` where NetworkX may convert the version.

For the functions that the backend lacks, a version has to become a graph of NetworkX. That happens if you allow
it, and once for as long as you keep the version:

```python
with nx.config(fallback_to_nx=True):
    assert nx.s_metric(roads) == 16
```

Some calls do not take a version, whatever is allowed. For them, make a graph with `cg.to_networkx(version)`:

- `nx.Graph(version)` and the short functions that only call a method of the graph (`nx.density`, `nx.degree`,
  `nx.subgraph`, drawing);
- functions that change the graph they get, because a version never changes: `nx.set_node_attributes`,
  `nx.double_edge_swap` and its like, `nx.maximum_spanning_arborescence` and `nx.minimum_spanning_arborescence`,
  `nx.relabel_nodes(..., copy=False)`, `nx.contracted_nodes(..., copy=False)` and `nx.centroid(..., attr="name")`.

A call with a version beside a graph of NetworkX, such as `nx.is_isomorphic(version, G)`, needs
`backend="chronograph"`, `backend_priority` or `fallback_to_nx`.

## What is converted, and when

For a graph of NetworkX, the backend reads its adjacency and the attributes that the function asks for. NetworkX
keeps the result with the graph (`G.__networkx_cache__`), so the next call starts at once. Every method and
function of NetworkX that changes a graph throws the result away, and the backend converts the graph as it is
then.

NetworkX does not notice when you write to its dictionaries yourself, as in `G[u][v]["weight"] = 3`, and says so
in a warning whenever it uses a kept result. Then:

- write `G.add_edge(u, v, weight=3)` or `nx.set_edge_attributes(...)` instead, or
- call `G.__networkx_cache__.clear()` afterwards, or
- turn the cache off: `nx.config.cache_converted_graphs = False`.

`nx.config.warnings_to_ignore.add("cache")` turns the warning off. Views (`G.subgraph(...)`,
`G.reverse(copy=False)`) are converted at every call, because they do not learn that their graph has changed. An iterator
goes on with the graph as it was at the call; in NetworkX, a change in between can reach it, or end it with an error.

A version never changes, so nothing of this concerns it. What the backend makes of a version stays with the object
that you pass: an attribute that has been asked for, parallel edges, and the graph of NetworkX for the functions that
the backend lacks. So give a version a name if you ask more than once, as in `then = version.as_of(150)`. That
graph is compared with the version before it is used again, value by value and type by type, and made anew if somebody
has changed it.

## What runs natively

A graph can be directed or not and have parallel edges and self-loops wherever NetworkX takes them. The second
column says what is left to NetworkX beside [what is said of weights](#limits). `s` and `t` stand for the two nodes
of a pair.

### Searches

| Function | Left to NetworkX |
|---|---|
| `bfs_edges` | `sort_neighbors` |
| `bfs_tree` | `sort_neighbors` |
| `bfs_predecessors` | `sort_neighbors` |
| `bfs_successors` | `sort_neighbors` |
| `bfs_layers` |  |
| `bfs_labeled_edges` |  |
| `descendants_at_distance` |  |
| `dfs_edges` | `sort_neighbors` |
| `dfs_tree` | `sort_neighbors` |
| `dfs_predecessors` | `sort_neighbors` |
| `dfs_successors` | `sort_neighbors` |
| `dfs_labeled_edges` | `sort_neighbors` |
| `dfs_preorder_nodes` | `sort_neighbors` |
| `dfs_postorder_nodes` | `sort_neighbors` |
| `edge_bfs` |  |
| `edge_dfs` |  |

### Shortest paths

| Function | Left to NetworkX |
|---|---|
| `shortest_path` |  |
| `shortest_path_length` |  |
| `average_shortest_path_length` | the method `floyd-warshall-numpy` |
| `has_path` |  |
| `all_shortest_paths` |  |
| `single_source_all_shortest_paths` |  |
| `all_pairs_all_shortest_paths` |  |
| `single_source_shortest_path` |  |
| `single_source_shortest_path_length` |  |
| `single_target_shortest_path` |  |
| `single_target_shortest_path_length` |  |
| `bidirectional_shortest_path` |  |
| `all_pairs_shortest_path` |  |
| `all_pairs_shortest_path_length` |  |
| `predecessor` |  |
| `dijkstra_path` |  |
| `dijkstra_path_length` |  |
| `dijkstra_predecessor_and_distance` |  |
| `bidirectional_dijkstra` |  |
| `single_source_dijkstra` |  |
| `single_source_dijkstra_path` |  |
| `single_source_dijkstra_path_length` |  |
| `multi_source_dijkstra` | negative weights with several sources |
| `multi_source_dijkstra_path` | negative weights with several sources |
| `multi_source_dijkstra_path_length` |  |
| `all_pairs_dijkstra` |  |
| `all_pairs_dijkstra_path` |  |
| `all_pairs_dijkstra_path_length` |  |
| `bellman_ford_path` |  |
| `bellman_ford_path_length` |  |
| `bellman_ford_predecessor_and_distance` |  |
| `single_source_bellman_ford` |  |
| `single_source_bellman_ford_path` |  |
| `single_source_bellman_ford_path_length` |  |
| `all_pairs_bellman_ford_path` |  |
| `all_pairs_bellman_ford_path_length` |  |
| `negative_edge_cycle` |  |
| `find_negative_cycle` | a self-loop of negative weight at the source |
| `johnson` |  |
| `floyd_warshall` |  |
| `floyd_warshall_predecessor_and_distance` |  |
| `astar_path` | negative weights |
| `astar_path_length` | negative weights |
| `all_simple_paths` |  |
| `all_simple_edge_paths` |  |
| `shortest_simple_paths` |  |
| `is_simple_path` |  |

### Components and connectivity

| Function | Left to NetworkX |
|---|---|
| `connected_components` |  |
| `number_connected_components` |  |
| `is_connected` |  |
| `node_connected_component` |  |
| `weakly_connected_components` |  |
| `number_weakly_connected_components` |  |
| `is_weakly_connected` |  |
| `strongly_connected_components` |  |
| `kosaraju_strongly_connected_components` | `source` |
| `number_strongly_connected_components` |  |
| `is_strongly_connected` |  |
| `attracting_components` |  |
| `number_attracting_components` |  |
| `is_attracting_component` |  |
| `is_semiconnected` |  |
| `condensation` | an `scc` without components |
| `biconnected_components` |  |
| `biconnected_component_edges` |  |
| `is_biconnected` |  |
| `articulation_points` |  |
| `bridges` | `root` |
| `has_bridges` | `root` |
| `edge_connectivity` | `flow_func`, `cutoff`, a single node, parallel edges and self-loops without `s` and `t` |
| `node_connectivity` | `flow_func`, a node with itself |
| `connectivity.local_edge_connectivity` | `flow_func`, `auxiliary`, `residual`, `cutoff` |
| `connectivity.local_node_connectivity` | `flow_func`, `auxiliary`, `residual`, `cutoff`, a node with itself |
| `average_node_connectivity` | `flow_func` |
| `all_pairs_node_connectivity` | `flow_func` |

### Flows

| Function | Left to NetworkX |
|---|---|
| `maximum_flow_value` | edges without a capacity, capacities that are no whole numbers from 0 to 2**64 - 1, `flow_func` |
| `minimum_cut` | edges without a capacity, capacities that are no whole numbers from 0 to 2**64 - 1, `flow_func` |
| `minimum_cut_value` | edges without a capacity, capacities that are no whole numbers from 0 to 2**64 - 1, `flow_func` |
| `min_cost_flow_cost` | multigraphs, costs and capacities that are no whole numbers from 0 to 2**64 - 1, demands that are no `int` |

### Directed acyclic graphs

| Function | Left to NetworkX |
|---|---|
| `descendants` |  |
| `ancestors` |  |
| `algorithms.dag.has_cycle` |  |
| `is_directed_acyclic_graph` |  |
| `topological_generations` |  |
| `topological_sort` |  |
| `lexicographical_topological_sort` |  |
| `all_topological_sorts` |  |
| `is_aperiodic` |  |
| `dag_longest_path` | multigraphs |
| `dag_longest_path_length` | multigraphs |
| `transitive_reduction` |  |
| `is_d_separator` |  |
| `is_minimal_d_separator` |  |
| `find_minimal_d_separator` |  |

### Cycles and walks

| Function | Left to NetworkX |
|---|---|
| `find_cycle` |  |
| `simple_cycles` |  |
| `cycle_basis` |  |
| `girth` |  |
| `is_eulerian` |  |
| `is_semieulerian` |  |
| `has_eulerian_path` |  |
| `eulerian_circuit` | a `source` that is no node |
| `eulerian_path` | a `source` that is no node |

### Centrality

| Function | Left to NetworkX |
|---|---|
| `degree_centrality` |  |
| `in_degree_centrality` |  |
| `out_degree_centrality` |  |
| `closeness_centrality` |  |
| `harmonic_centrality` | negative distances |
| `betweenness_centrality` | negative weights |
| `edge_betweenness_centrality` | negative weights |
| `betweenness_centrality_subset` | negative weights |
| `edge_betweenness_centrality_subset` | negative weights, self-loops of weight 0 |
| `eigenvector_centrality` | an `nstart` for other nodes than all, or one that adds up to 0 |
| `katz_centrality` | an `nstart` for other nodes than all |
| `pagerank` | infinite values for nodes |
| `hits` | the method `svd`, hubs or authorities that add up to 0 |
| `voterank` |  |
| `laplacian_centrality` | directed graphs, weights that are no whole numbers from 0 to 2**53, numbers whose squares NumPy does not hold |
| `subgraph_centrality` | `normalized=True`, an edge with the weight 0 |
| `estrada_index` | an edge with the weight 0 |
| `communicability` |  |
| `communicability_betweenness_centrality` | graphs of several components, an edge with the weight 0 |

### Distances and cuts

| Function | Left to NetworkX |
|---|---|
| `eccentricity` |  |
| `diameter` | `usebounds` |
| `radius` | `usebounds` |
| `center` | `usebounds` |
| `periphery` | `usebounds` |
| `harmonic_diameter` |  |
| `centroid` | `attr` |
| `tree.centroid` |  |
| `wiener_index` |  |
| `efficiency` |  |
| `global_efficiency` |  |
| `local_efficiency` | multigraphs, self-loops |
| `resistance_distance` | the distances of more than one pair, multigraphs, weights that are no whole numbers from 1 to 2**53, `invert_weight=False` |
| `effective_graph_resistance` | multigraphs, weights that are no whole numbers from 1 to 2**53, `invert_weight=False` |
| `kemeny_constant` | weights that are no whole numbers from 1 to 2**53 |
| `cut_size` |  |
| `normalized_cut_size` |  |
| `volume` |  |
| `conductance` |  |
| `edge_expansion` |  |
| `mixing_expansion` |  |
| `node_expansion` |  |
| `boundary_expansion` |  |
| `node_boundary` |  |
| `edge_boundary` | `data`, `keys` |

### Triangles, cliques and cores

| Function | Left to NetworkX |
|---|---|
| `triangles` |  |
| `transitivity` | directed graphs |
| `clustering` | weights that are no whole numbers from 0 to 2**53 or are all 0, weights beside self-loops |
| `average_clustering` | weights that are no whole numbers from 0 to 2**53 or are all 0, weights beside self-loops |
| `square_clustering` | directed graphs |
| `generalized_degree` |  |
| `triadic_census` | `nodelist`, multigraphs |
| `find_cliques` |  |
| `find_cliques_recursive` |  |
| `node_clique_number` | `cliques` |
| `chordal_graph_cliques` | graphs that are not chordal, directed graphs, multigraphs, self-loops |
| `chordal_graph_treewidth` | self-loops, graphs without nodes |
| `core_number` | directed graphs |
| `onion_layers` |  |
| `rich_club_coefficient` | `normalized=True` |

### Trees

| Function | Left to NetworkX |
|---|---|
| `is_tree` |  |
| `is_forest` |  |
| `is_arborescence` |  |
| `is_branching` |  |
| `minimum_spanning_tree` | the algorithms `prim` and `boruvka` |
| `maximum_spanning_tree` | the algorithms `prim` and `boruvka` |
| `minimum_spanning_edges` | the algorithms `prim` and `boruvka` |
| `maximum_spanning_edges` | the algorithms `prim` and `boruvka` |
| `number_of_spanning_trees` | weights that are no whole numbers from 0 to 2**53 |

### Communities

| Function | Left to NetworkX |
|---|---|
| `community.modularity` |  |
| `community.partition_quality` |  |
| `community.is_partition` |  |
| `community.is_cover` |  |
| `community.greedy_modularity_communities` | directed graphs, weights that are no whole numbers from 0 to 2**53 or are all 0, nodes without an order, an infinite `resolution` |
| `community.label_propagation_communities` | multigraphs, self-loops |
| `community.k_clique_communities` | `cliques` |

### Links and roles

| Function | Left to NetworkX |
|---|---|
| `resource_allocation_index` | a pair of one node |
| `adamic_adar_index` | a pair of one node |
| `jaccard_coefficient` | a pair of one node |
| `preferential_attachment` |  |
| `common_neighbor_centrality` | a pair of one node, an `alpha` that is not from 0 to 1 |
| `simrank_similarity` | weights that are no whole numbers from 0 to 2**53, an `importance_factor` that is not from 0 to 1, no iterations |
| `constraint` | `nodes`, multigraphs, self-loops, graphs without nodes, nodes with predecessors only, weights that are no whole numbers from 1 to 2**53 |
| `local_constraint` | multigraphs, self-loops, weights that are no whole numbers from 1 to 2**53, a `v` that is no node |
| `effective_size` | `nodes`, `weight`, directed graphs, multigraphs, self-loops, graphs without nodes |
| `reciprocity` | `nodes` of undirected graphs |
| `overall_reciprocity` |  |
| `average_neighbor_degree` | weights of multigraphs |
| `average_degree_connectivity` | weights of multigraphs |
| `degree_assortativity_coefficient` | `nodes`, multigraphs, graphs without edges, weights that are no whole numbers from 0 to 2**53, numbers whose squares NumPy does not hold, directed graphs with one value at one end of all edges and several at the other |
| `attribute_assortativity_coefficient` | `nodes`, multigraphs, graphs without edges, nodes without the attribute |
| `numeric_assortativity_coefficient` | `nodes`, multigraphs, graphs without edges, nodes without the attribute, values that are no `int` or `float`, numbers whose squares NumPy does not hold, directed graphs with one value at one end of all edges and several at the other |
| `voronoi_cells` | negative weights |
| `node_classification.harmonic_function` | weights that are no whole numbers from 0 to 2**53, labels of several types or of others than `bool`, `int`, `float` and `str` |
| `node_classification.local_and_global_consistency` | weights that are no whole numbers from 0 to 2**53, labels of several types or of others than `bool`, `int`, `float` and `str`, an `alpha` that is not from 0 to 1 |

### Kinds of graphs

| Function | Left to NetworkX |
|---|---|
| `is_empty` |  |
| `isolates` |  |
| `is_isolate` |  |
| `number_of_isolates` |  |
| `number_of_selfloops` |  |
| `is_regular` |  |
| `is_k_regular` |  |
| `is_planar` | directed graphs |
| `is_chordal` | self-loops |
| `is_dominating_set` |  |
| `is_tournament` |  |
| `tournament.is_reachable` | graphs that are no tournament, what is no node |
| `tournament.is_strongly_connected` | graphs that are no tournament |
| `tournament.score_sequence` |  |
| `is_bipartite` |  |
| `bipartite.is_bipartite_node_set` | graphs that are not bipartite |
| `bipartite.color` |  |
| `bipartite.sets` |  |
| `bipartite.density` |  |
| `bipartite.degree_centrality` |  |
| `bipartite.closeness_centrality` |  |
| `bipartite.betweenness_centrality` |  |
| `greedy_color` | strategies but `largest_first`, `interchange`, directed graphs, multigraphs |
| `maximal_matching` |  |
| `is_matching` |  |
| `is_maximal_matching` | multigraphs |
| `is_perfect_matching` |  |
| `is_isomorphic` | `node_match`, `edge_match` |
| `vf2pp_is_isomorphic` | `node_label` |
| `could_be_isomorphic` | directed graphs |
| `fast_could_be_isomorphic` | directed graphs |
| `faster_could_be_isomorphic` | directed graphs |
| `weisfeiler_lehman_graph_hash` | `edge_attr`, labels that are not ASCII |
| `weisfeiler_lehman_subgraph_hashes` | `edge_attr`, labels that are not ASCII |

## What does not run natively

These functions have a namesake in `chronograph.algorithms` or `chronograph.generators`, but the backend does not
offer them, because their results would not be the same. For a version, call the namesake: it takes a version, and
its result is defined.

They draw random numbers, and the generators differ:

- `asyn_lpa_communities`, `fast_label_propagation_communities`, `louvain_communities`, `leiden_communities`,
- `kernighan_lin_bisection`, `maximal_independent_set`, `connected_double_edge_swap`, `double_edge_swap`,
- `directed_edge_swap`, `lattice_reference`, `random_reference`, `omega`, `sigma`, `random_tournament`,
- `barabasi_albert_graph`, `gnm_random_graph`, `gnp_random_graph`, `newman_watts_strogatz_graph`,
- `powerlaw_cluster_graph`, `random_geometric_graph`, `random_labeled_tree`, `random_regular_graph`,
- `watts_strogatz_graph`, `planted_partition_graph`, `stochastic_block_model`.

Several answers are right, and NetworkX chooses one by the order of a set, by rounding or by the steps of another
algorithm (their values are offered: `maximum_flow_value`, `minimum_cut_value`, `min_cost_flow_cost`,
`edge_connectivity`, `node_connectivity`):

- `maximum_flow`, `min_cost_flow`, `minimum_edge_cut`, `minimum_node_cut`, `stoer_wagner`,
- `max_weight_matching`, `min_weight_matching`, `hopcroft_karp_matching`, `minimum_weight_full_matching`,
- `min_edge_cover`, `max_weight_clique`, `minimum_cycle_basis`, `dominating_set`, `check_planarity`,
- `lowest_common_ancestor`, `all_pairs_lowest_common_ancestor`, `hamiltonian_path`, `girvan_newman`.

They approximate, each implementation in its own way:

- `max_clique`, `maximum_independent_set`, `densest_subgraph`, `steiner_tree`, `christofides`, `greedy_tsp`,
- `traveling_salesman_problem`, `treewidth_min_degree`, `treewidth_min_fill_in`,
- `algebraic_connectivity`, `fiedler_vector`, `spectral_ordering`.

They make a graph of NetworkX, which takes most of their time whoever does it:

- `k_core`, `k_shell`, `k_crust`, `k_corona`, `k_truss`, `ego_graph`, `line_graph`, `transitive_closure`,
- `complement`, `reverse`, `compose`, `difference`, `intersection`, `symmetric_difference`, `union`,
- `disjoint_union`, `cartesian_product`, `lexicographic_product`, `strong_product`, `tensor_product`, `power`,
- `contracted_nodes`, `quotient_graph`, `relabel_nodes`, `complete_to_chordal_graph`, `gomory_hu_tree`,
- `maximum_branching`, `maximum_spanning_arborescence`, `minimum_spanning_arborescence`,
- `balanced_tree`, `barbell_graph`, `binomial_tree`, `caveman_graph`, `circulant_graph`,
- `circular_ladder_graph`, `complete_bipartite_graph`, `complete_graph`, `complete_multipartite_graph`,
- `connected_caveman_graph`, `cycle_graph`, `empty_graph`, `florentine_families_graph`, `full_rary_tree`,
- `grid_2d_graph`, `havel_hakimi_graph`, `hypercube_graph`, `karate_club_graph`, `krackhardt_kite_graph`,
- `ladder_graph`, `lollipop_graph`, `path_graph`, `petersen_graph`, `star_graph`, `turan_graph`,
- `wheel_graph`.

They return arrays of NumPy or expressions of SymPy, or take no graph:

- `adjacency_spectrum`, `laplacian_spectrum`, `chromatic_polynomial`, `tutte_polynomial`, `is_graphical`.

All other functions of NetworkX have no namesake in Chronograph and are left to NetworkX.

## Settings

The settings are those of NetworkX; the backend has none of its own.

| Setting | Variable | What it does here |
|---|---|---|
| `nx.config.backend_priority = ["chronograph"]` | `NETWORKX_BACKEND_PRIORITY=chronograph` | a call runs on the backend if it can and if that is worth the conversion, unless the function returns a graph |
| `nx.config.backend_priority.generators = ["chronograph"]` | `NETWORKX_BACKEND_PRIORITY_GENERATORS=chronograph` | the same for the functions that return a graph |
| `nx.config.fallback_to_nx = True` | `NETWORKX_FALLBACK_TO_NX=1` | a version is converted for the functions that the backend lacks |
| `nx.config.cache_converted_graphs = False` | `NETWORKX_CACHE_CONVERTED_GRAPHS=` | nothing is kept with a graph or with a version |
| `nx.config.warnings_to_ignore.add("cache")` | `NETWORKX_WARNINGS_TO_IGNORE=cache` | no warning when a kept conversion is used |

NetworkX counts six of the offered functions among the generators of graphs, because they return one: `bfs_tree`,
`dfs_tree`, `condensation`, `minimum_spanning_tree`, `maximum_spanning_tree` and `transitive_reduction`. In a block:

```python
with nx.config.backend_priority(algos=["chronograph"], generators=["chronograph"]):
    tree = nx.minimum_spanning_tree(G)
    lengths = nx.shortest_path_length(tree, 0)
```

With `backend_priority`, NetworkX asks the backend whether a call is worth the conversion of its graph. It says no for

- what NetworkX does in less time than any call of a backend takes, such as `is_empty` and `is_matching`;
- what takes less time than the conversion, such as `degree_centrality`, unless the graph is converted already. Paths
  between two given nodes (`has_path`, `shortest_path`), searches that go no further than a given limit (`cutoff`,
  `depth_limit`) and the cut between two given groups (`conductance` with `T`) count here as well;
- a single search through a graph with fewer than 250 nodes, such as `connected_components` and `bfs_edges`;
- a few of the nodes or pairs: `clustering`, `triangles` and their like for some `nodes`, because the backend looks at all
  of them (so ask a version for all nodes at once, not for one after the other), and `jaccard_coefficient` and its like
  for fewer pairs than the graph has nodes;
- what is given or plain to see: `diameter` with eccentricities (`e`), `closeness_centrality` with distances (`sp`),
  and `is_isomorphic` for graphs with different numbers of nodes;
- what NumPy and SciPy do in less time, if they are installed: `effective_graph_resistance`, `estrada_index`,
  `kemeny_constant`, `number_of_spanning_trees` and `subgraph_centrality`.

That comes from measurements: `python scripts/bench_networkx.py --every` says for every function from which call on the
conversion has paid for itself. A call with `backend="chronograph"` always runs, and so does one with a version.

A call is one native call like any other: other threads run meanwhile, Ctrl+C ends it, and so does
[`cg.cancellation(timeout=...)`](python-api.md#stopping-long-calls). An iterator that has been interrupted ends there,
as a generator does. After an interrupted conversion, the next call begins it anew; until then, NetworkX has a note of
it in `G.__networkx_cache__`.

## Limits

- **Weights are `int` or `float`.** `int` is exact from `-2**63` to `2**64 - 1`; paths add whole numbers without
  rounding, whatever their size. Where a missing weight counts as 1 for NetworkX, it does here. Other
  values are left to NetworkX: `bool`, `None`, NaN, NumPy scalars, `Fraction` and larger numbers. So are weights
  given by a function.
- **What calculates with floats takes no whole number that a float does not hold.** `pagerank` and its like leave
  whole weights beyond `2**53` to NetworkX, which rounds them, and infinite ones.
- **`weight=None` means what it means in NetworkX.** Most functions count every edge as 1 then. Those for which NetworkX
  documents only a name (`dijkstra_path`, `dag_longest_path`, `minimum_spanning_edges`, `maximum_flow_value` and their
  like) look for an attribute with the name `None`, and take their default for an edge without it.
- **Arguments are of the types that NetworkX documents.** Others are left to it, with whatever comes of them: NaN and
  text as a limit, `True` as the name of an attribute, what cannot be hashed as a node, a wrong number of arguments. So
  is an iterator, which can be read only once, but for the `communities` of `is_partition`, `is_cover` and `modularity`,
  and the `topo_order` of `dag_longest_path`.
- **Some functions take only whole numbers from 0 on**, because the library behind them is exact. The tables
  say which.
- **A graph class with an adjacency of its own** (a subclass that overrides `neighbors` or `edges`, say) is left to
  NetworkX, and so is a view in which an edge has other attributes at its two ends
  (`D.to_undirected(as_view=True)` where two directed edges meet).
- **NumPy is not needed**, even where NetworkX needs it (`pagerank`, `hits`, `subgraph_centrality`).
- NetworkX 3.6 lacks some of the corrections that the backend has. So `hits`, `floyd_warshall`,
  `floyd_warshall_predecessor_and_distance`, `node_connectivity` and `community.is_cover` are offered from 3.7 on. In 3.6,
  the backend also leaves to it: `average_shortest_path_length` with the method `floyd-warshall`, `all_shortest_paths` and
  its like with weights that are not greater than 0, `communicability` with an edge of the weight 0, and
  `vf2pp_is_isomorphic` for a directed graph beside an undirected one.
- Before NetworkX 3.6, the backend offers nothing, and all calls run in NetworkX.

## Numbers

Measured on 2026-12-29 on a runner of GitHub (Intel(R) Xeon(R) 6975P-C, 4 threads, Linux) with
CPython 3.13.18, NetworkX 3.7 and SciPy
([run 52431062777](https://github.com/yoichiozaki/chronograph/actions/runs/52431062777)):

```
python scripts/bench_networkx.py
```

The graphs are random, with four edges for each node and whole numbers as weights. The times are medians of
5 measurements, and the results were compared with those of NetworkX before.

| Conversion | 1,000 edges | 10,000 edges | 100,000 edges |
|---|---:|---:|---:|
| edges | 82.2 µs | 1.28 ms | 23.6 ms |
| edges and weights | 125 µs | 1.98 ms | 39.4 ms |
| a version, from its graph | 762 µs | 9.36 ms | 148 ms |
| the adjacency of a version, once | 31.3 µs | 160 µs | 2.55 ms |

How long a call takes: in NetworkX, with the backend for the first time and once the graph has been converted, and
for a version in the place of the graph. A dash stands for more than a minute.

| With 100,000 edges | NetworkX | The first call | The next one | For a version |
|---|---:|---:|---:|---:|
| `connected_components` | 23.7 ms | 23.1 ms | 1.55 ms | 3.94 ms |
| `single_source_shortest_path_length` | 25.6 ms | 25.5 ms | 2.21 ms | 4.26 ms |
| `single_source_dijkstra_path_length` | 142 ms | 48.8 ms | 9.24 ms | 12.7 ms |
| `single_source_dijkstra_path` | 167 ms | 55.4 ms | 15.1 ms | 20.9 ms |
| `dfs_preorder_nodes` | 45.4 ms | 26.3 ms | 2.31 ms | 3.66 ms |
| `shortest_path_length` of two nodes | 68.1 µs | 23 ms | 24 µs | 13.8 µs |
| `dijkstra_path_length` of two nodes | 29.9 ms | 36.5 ms | 2.14 ms | 2.15 ms |
| `betweenness_centrality`, `k=100` | 10.5 s | 124 ms | 99.2 ms | 103 ms |
| `closeness_centrality` | — | 5.67 s | 5.64 s | 5.65 s |
| `pagerank` | 130 ms | 49.3 ms | 4.75 ms | 7.85 ms |
| `triangles` | 129 ms | 51.3 ms | 8.57 ms | 8.03 ms |
| `clustering` | 424 ms | 51.8 ms | 10.1 ms | 9.94 ms |
| `core_number` | 106 ms | 49.8 ms | 6.57 ms | 6 ms |
| `find_cliques` | 239 ms | 123 ms | 92.7 ms | 102 ms |
| `label_propagation_communities` | 979 ms | 74.4 ms | 30.4 ms | 33.1 ms |
| `minimum_spanning_edges` | 211 ms | 57.8 ms | 14 ms | 17.1 ms |
| `greedy_color` | 59 ms | 57.8 ms | 14.2 ms | 19.8 ms |
| `strongly_connected_components` | 45.7 ms | 31 ms | 3.29 ms | 5.77 ms |
| `topological_sort` | 35.8 ms | 26.4 ms | 2.19 ms | 3.69 ms |
| `dag_longest_path_length` | 148 ms | 38.7 ms | 2.52 ms | 3.06 ms |
| `number_of_isolates` | 5.74 ms | 27.5 ms | 1.77 ms | 1.47 ms |

| With 1,000 edges | NetworkX | The first call | The next one | For a version |
|---|---:|---:|---:|---:|
| `connected_components` | 56.1 µs | 104 µs | 17.8 µs | 17.7 µs |
| `single_source_shortest_path_length` | 66.2 µs | 115 µs | 25 µs | 23.4 µs |
| `single_source_dijkstra_path_length` | 424 µs | 192 µs | 47.3 µs | 42.9 µs |
| `single_source_dijkstra_path` | 510 µs | 226 µs | 79.2 µs | 88.2 µs |
| `dfs_preorder_nodes` | 187 µs | 116 µs | 29.6 µs | 23.5 µs |
| `shortest_path_length` of two nodes | 14.3 µs | 104 µs | 17.8 µs | 7.84 µs |
| `dijkstra_path_length` of two nodes | 297 µs | 170 µs | 29.8 µs | 20.9 µs |
| `betweenness_centrality`, `k=100` | 33.6 ms | 753 µs | 634 µs | 670 µs |
| `closeness_centrality` | 16.4 ms | 732 µs | 616 µs | 637 µs |
| `pagerank` | 1.16 ms | 227 µs | 90.8 µs | 96.7 µs |
| `triangles` | 802 µs | 333 µs | 81.6 µs | 63.2 µs |
| `clustering` | 3.17 ms | 339 µs | 104 µs | 85.5 µs |
| `core_number` | 367 µs | 290 µs | 58.1 µs | 41.2 µs |
| `find_cliques` | 1.4 ms | 834 µs | 728 µs | 744 µs |
| `label_propagation_communities` | 3.76 ms | 474 µs | 228 µs | 234 µs |
| `minimum_spanning_edges` | 949 µs | 273 µs | 121 µs | 124 µs |
| `greedy_color` | 247 µs | 409 µs | 145 µs | 144 µs |
| `strongly_connected_components` | 165 µs | 113 µs | 27.5 µs | 26.9 µs |
| `topological_sort` | 157 µs | 118 µs | 33.7 µs | 30.3 µs |
| `dag_longest_path_length` | 617 µs | 155 µs | 35.1 µs | 22.1 µs |
| `number_of_isolates` | 26.8 µs | 113 µs | 22.5 µs | 15.6 µs |

- **A conversion takes about as long as one pass of NetworkX through the graph.** So the first call of a function that
  goes through the graph once gains little: 23.1 ms instead of 23.7 ms for
  `connected_components`. The next one takes 1.55 ms.
- **What takes NetworkX long gains at once.** `betweenness_centrality` with 100 sources takes
  124 ms with its conversion instead of 10.5 s.
- **What NetworkX does in a moment is not worth a conversion.** `shortest_path_length` between two nodes takes it
  68.1 µs, and the conversion 23.6 ms. With `backend_priority`, such a call stays with NetworkX, and so do
  most calls for small graphs ([settings](#settings)).
- **A version needs no conversion.** The first function of any kind that reads a version lays out its adjacency. That
  takes 2.55 ms for 100,000 edges, and stays with the version.

## How it is tested

NetworkX's own test suite runs with the backend in every run of the CI, on Linux: `scripts/networkx_suite.py` sets
`NETWORKX_TEST_BACKEND=chronograph`, and then NetworkX converts the graphs of its tests and calls the backend for
every function that it offers. With NetworkX 3.7, 9,127 tests pass, 60 are skipped and 741 fail that NetworkX
expects to fail. That is the same without the backend, but for two tests: one changes its graph while a generator
runs, and one calls a function that no backend has. They stand in `scripts/networkx_suite.toml` with the reason,
and so do the numbers; the run fails if any of that changes. 245 of the 247 functions run natively in these tests, all
but `floyd_warshall` and `local_edge_connectivity`.

`tests/python/test_networkx_backend.py` calls every offered function with and without the backend for random
graphs of every kind and compares type, order, values and errors, for graphs and for versions. It gives each argument
values of every kind, holds each refusal against the tables above, and changes graphs in every way between two calls.
[Decision 117](decisions.md) says why the backend is built the way it is.
