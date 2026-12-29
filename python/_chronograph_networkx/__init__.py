"""What NetworkX is told of the backend ``chronograph`` at every ``import networkx``.

NetworkX calls :func:`get_info` by the entry point ``networkx.backend_info`` whether or not anybody uses the
backend. So this package is not a part of :mod:`chronograph`, whose import loads the native module, and it imports
nothing itself. The backend is :mod:`chronograph._networkx`.
"""

_WHOLE = "weights that are no whole numbers from 0 to 2**53"
_POSITIVE = "weights that are no whole numbers from 1 to 2**53"
_CAPACITY = "edges without a capacity, capacities that are no whole numbers from 0 to 2**64 - 1, `flow_func`"
_LOOPS = "self-loops"
_MULTI = "multigraphs"
_DIRECTED = "directed graphs"
_SORTED = "`sort_neighbors`"
_SEVERAL = "negative weights with several sources"
_FLOW = "`flow_func`"
_AGAIN = "`flow_func`, `auxiliary`, `residual`, `cutoff`"
_NO_ZERO = "an edge with the weight 0"
_EDGELESS = "graphs without edges"
_NODELESS = "graphs without nodes"
_SPANNING = "the algorithms `prim` and `boruvka`"
_PAIRS = "a pair of one node"
_SQUARES = "numbers whose squares NumPy does not hold"
_ONE_END = "directed graphs with one value at one end of all edges and several at the other"
_LABELS = "labels of several types or of others than `bool`, `int`, `float` and `str`"

#: The functions that the backend offers by their names in the registry of NetworkX 3.7, in groups, each with what it
#: leaves to NetworkX.
GROUPS: dict[str, dict[str, str]] = {
    "Searches": {
        "bfs_edges": _SORTED,
        "bfs_tree": _SORTED,
        "bfs_predecessors": _SORTED,
        "bfs_successors": _SORTED,
        "bfs_layers": "",
        "bfs_labeled_edges": "",
        "descendants_at_distance": "",
        "dfs_edges": _SORTED,
        "dfs_tree": _SORTED,
        "dfs_predecessors": _SORTED,
        "dfs_successors": _SORTED,
        "dfs_labeled_edges": _SORTED,
        "dfs_preorder_nodes": _SORTED,
        "dfs_postorder_nodes": _SORTED,
        "edge_bfs": "",
        "edge_dfs": "",
    },
    "Shortest paths": {
        "shortest_path": "",
        "shortest_path_length": "",
        "average_shortest_path_length": "the method `floyd-warshall-numpy`",
        "has_path": "",
        "all_shortest_paths": "",
        "single_source_all_shortest_paths": "",
        "all_pairs_all_shortest_paths": "",
        "single_source_shortest_path": "",
        "single_source_shortest_path_length": "",
        "single_target_shortest_path": "",
        "single_target_shortest_path_length": "",
        "bidirectional_shortest_path": "",
        "all_pairs_shortest_path": "",
        "all_pairs_shortest_path_length": "",
        "predecessor": "",
        "dijkstra_path": "",
        "dijkstra_path_length": "",
        "dijkstra_predecessor_and_distance": "",
        "bidirectional_dijkstra": "",
        "single_source_dijkstra": "",
        "single_source_dijkstra_path": "",
        "single_source_dijkstra_path_length": "",
        "multi_source_dijkstra": _SEVERAL,
        "multi_source_dijkstra_path": _SEVERAL,
        "multi_source_dijkstra_path_length": "",
        "all_pairs_dijkstra": "",
        "all_pairs_dijkstra_path": "",
        "all_pairs_dijkstra_path_length": "",
        "bellman_ford_path": "",
        "bellman_ford_path_length": "",
        "bellman_ford_predecessor_and_distance": "",
        "single_source_bellman_ford": "",
        "single_source_bellman_ford_path": "",
        "single_source_bellman_ford_path_length": "",
        "all_pairs_bellman_ford_path": "",
        "all_pairs_bellman_ford_path_length": "",
        "negative_edge_cycle": "",
        "find_negative_cycle": "a self-loop of negative weight at the source",
        "johnson": "",
        "floyd_warshall": "",
        "floyd_warshall_predecessor_and_distance": "",
        "astar_path": "negative weights",
        "astar_path_length": "negative weights",
        "all_simple_paths": "",
        "all_simple_edge_paths": "",
        "shortest_simple_paths": "",
        "is_simple_path": "",
    },
    "Components and connectivity": {
        "connected_components": "",
        "number_connected_components": "",
        "is_connected": "",
        "node_connected_component": "",
        "weakly_connected_components": "",
        "number_weakly_connected_components": "",
        "is_weakly_connected": "",
        "strongly_connected_components": "",
        "kosaraju_strongly_connected_components": "`source`",
        "number_strongly_connected_components": "",
        "is_strongly_connected": "",
        "attracting_components": "",
        "number_attracting_components": "",
        "is_attracting_component": "",
        "is_semiconnected": "",
        "condensation": "an `scc` without components",
        "biconnected_components": "",
        "biconnected_component_edges": "",
        "is_biconnected": "",
        "articulation_points": "",
        "bridges": "`root`",
        "has_bridges": "`root`",
        "edge_connectivity": "`flow_func`, `cutoff`, a single node, parallel edges and self-loops without `s` and `t`",
        "node_connectivity": "`flow_func`, a node with itself",
        "local_edge_connectivity": _AGAIN,
        "local_node_connectivity": _AGAIN + ", a node with itself",
        "average_node_connectivity": _FLOW,
        "all_pairs_node_connectivity": _FLOW,
    },
    "Flows": {
        "maximum_flow_value": _CAPACITY,
        "minimum_cut": _CAPACITY,
        "minimum_cut_value": _CAPACITY,
        "min_cost_flow_cost": (
            f"{_MULTI}, costs and capacities that are no whole numbers from 0 to 2**64 - 1, demands that are no `int`"
        ),
    },
    "Directed acyclic graphs": {
        "descendants": "",
        "ancestors": "",
        "has_cycle": "",
        "is_directed_acyclic_graph": "",
        "topological_generations": "",
        "topological_sort": "",
        "lexicographical_topological_sort": "",
        "all_topological_sorts": "",
        "is_aperiodic": "",
        "dag_longest_path": _MULTI,
        "dag_longest_path_length": _MULTI,
        "transitive_reduction": "",
        "is_d_separator": "",
        "is_minimal_d_separator": "",
        "find_minimal_d_separator": "",
    },
    "Cycles and walks": {
        "find_cycle": "",
        "simple_cycles": "",
        "cycle_basis": "",
        "girth": "",
        "is_eulerian": "",
        "is_semieulerian": "",
        "has_eulerian_path": "",
        "eulerian_circuit": "a `source` that is no node",
        "eulerian_path": "a `source` that is no node",
    },
    "Centrality": {
        "degree_centrality": "",
        "in_degree_centrality": "",
        "out_degree_centrality": "",
        "closeness_centrality": "",
        "harmonic_centrality": "negative distances",
        "betweenness_centrality": "negative weights",
        "edge_betweenness_centrality": "negative weights",
        "betweenness_centrality_subset": "negative weights",
        "edge_betweenness_centrality_subset": "negative weights, self-loops of weight 0",
        "eigenvector_centrality": "an `nstart` for other nodes than all, or one that adds up to 0",
        "katz_centrality": "an `nstart` for other nodes than all",
        "pagerank": "infinite values for nodes",
        "hits": "the method `svd`, hubs or authorities that add up to 0",
        "voterank": "",
        "laplacian_centrality": f"{_DIRECTED}, {_WHOLE}, {_SQUARES}",
        "subgraph_centrality": f"`normalized=True`, {_NO_ZERO}",
        "estrada_index": _NO_ZERO,
        "communicability": "",
        "communicability_betweenness_centrality": f"graphs of several components, {_NO_ZERO}",
    },
    "Distances and cuts": {
        "eccentricity": "",
        "diameter": "`usebounds`",
        "radius": "`usebounds`",
        "center": "`usebounds`",
        "periphery": "`usebounds`",
        "harmonic_diameter": "",
        "centroid": "`attr`",
        "tree_centroid": "",
        "wiener_index": "",
        "efficiency": "",
        "global_efficiency": "",
        "local_efficiency": f"{_MULTI}, {_LOOPS}",
        "resistance_distance": f"the distances of more than one pair, {_MULTI}, {_POSITIVE}, `invert_weight=False`",
        "effective_graph_resistance": f"{_MULTI}, {_POSITIVE}, `invert_weight=False`",
        "kemeny_constant": _POSITIVE,
        "cut_size": "",
        "normalized_cut_size": "",
        "volume": "",
        "conductance": "",
        "edge_expansion": "",
        "mixing_expansion": "",
        "node_expansion": "",
        "boundary_expansion": "",
        "node_boundary": "",
        "edge_boundary": "`data`, `keys`",
    },
    "Triangles, cliques and cores": {
        "triangles": "",
        "transitivity": _DIRECTED,
        "clustering": f"{_WHOLE} or are all 0, weights beside self-loops",
        "average_clustering": f"{_WHOLE} or are all 0, weights beside self-loops",
        "square_clustering": _DIRECTED,
        "generalized_degree": "",
        "triadic_census": f"`nodelist`, {_MULTI}",
        "find_cliques": "",
        "find_cliques_recursive": "",
        "node_clique_number": "`cliques`",
        "chordal_graph_cliques": f"graphs that are not chordal, {_DIRECTED}, {_MULTI}, {_LOOPS}",
        "chordal_graph_treewidth": f"{_LOOPS}, {_NODELESS}",
        "core_number": _DIRECTED,
        "onion_layers": "",
        "rich_club_coefficient": "`normalized=True`",
    },
    "Trees": {
        "is_tree": "",
        "is_forest": "",
        "is_arborescence": "",
        "is_branching": "",
        "minimum_spanning_tree": _SPANNING,
        "maximum_spanning_tree": _SPANNING,
        "minimum_spanning_edges": _SPANNING,
        "maximum_spanning_edges": _SPANNING,
        "number_of_spanning_trees": _WHOLE,
    },
    "Communities": {
        "modularity": "",
        "partition_quality": "",
        "is_partition": "",
        "is_cover": "",
        "greedy_modularity_communities": (
            f"{_DIRECTED}, {_WHOLE} or are all 0, nodes without an order, an infinite `resolution`"
        ),
        "label_propagation_communities": f"{_MULTI}, {_LOOPS}",
        "k_clique_communities": "`cliques`",
    },
    "Links and roles": {
        "resource_allocation_index": _PAIRS,
        "adamic_adar_index": _PAIRS,
        "jaccard_coefficient": _PAIRS,
        "preferential_attachment": "",
        "common_neighbor_centrality": f"{_PAIRS}, an `alpha` that is not from 0 to 1",
        "simrank_similarity": f"{_WHOLE}, an `importance_factor` that is not from 0 to 1, no iterations",
        "constraint": f"`nodes`, {_MULTI}, {_LOOPS}, {_NODELESS}, nodes with predecessors only, {_POSITIVE}",
        "local_constraint": f"{_MULTI}, {_LOOPS}, {_POSITIVE}, a `v` that is no node",
        "effective_size": f"`nodes`, `weight`, {_DIRECTED}, {_MULTI}, {_LOOPS}, {_NODELESS}",
        "reciprocity": "`nodes` of undirected graphs",
        "overall_reciprocity": "",
        "average_neighbor_degree": "weights of multigraphs",
        "average_degree_connectivity": "weights of multigraphs",
        "degree_assortativity_coefficient": f"`nodes`, {_MULTI}, {_EDGELESS}, {_WHOLE}, {_SQUARES}, {_ONE_END}",
        "attribute_assortativity_coefficient": f"`nodes`, {_MULTI}, {_EDGELESS}, nodes without the attribute",
        "numeric_assortativity_coefficient": (
            f"`nodes`, {_MULTI}, {_EDGELESS}, nodes without the attribute, values that are no `int` or `float`, "
            f"{_SQUARES}, {_ONE_END}"
        ),
        "voronoi_cells": "negative weights",
        "harmonic_function": f"{_WHOLE}, {_LABELS}",
        "local_and_global_consistency": f"{_WHOLE}, {_LABELS}, an `alpha` that is not from 0 to 1",
    },
    "Kinds of graphs": {
        "is_empty": "",
        "isolates": "",
        "is_isolate": "",
        "number_of_isolates": "",
        "number_of_selfloops": "",
        "is_regular": "",
        "is_k_regular": "",
        "is_planar": _DIRECTED,
        "is_chordal": _LOOPS,
        "is_dominating_set": "",
        "is_tournament": "",
        "is_reachable": "graphs that are no tournament, what is no node",
        "tournament_is_strongly_connected": "graphs that are no tournament",
        "score_sequence": "",
        "is_bipartite": "",
        "is_bipartite_node_set": "graphs that are not bipartite",
        "color": "",
        "sets": "",
        "density": "",
        "bipartite_degree_centrality": "",
        "bipartite_closeness_centrality": "",
        "bipartite_betweenness_centrality": "",
        "greedy_color": f"strategies but `largest_first`, `interchange`, {_DIRECTED}, {_MULTI}",
        "maximal_matching": "",
        "is_matching": "",
        "is_maximal_matching": _MULTI,
        "is_perfect_matching": "",
        "is_isomorphic": "`node_match`, `edge_match`",
        "vf2pp_is_isomorphic": "`node_label`",
        "could_be_isomorphic": _DIRECTED,
        "fast_could_be_isomorphic": _DIRECTED,
        "faster_could_be_isomorphic": _DIRECTED,
        "weisfeiler_lehman_graph_hash": "`edge_attr`, labels that are not ASCII",
        "weisfeiler_lehman_subgraph_hashes": "`edge_attr`, labels that are not ASCII",
    },
}

#: Those with other results before NetworkX 3.7, and names of before.
_SINCE_3_7 = ("floyd_warshall", "floyd_warshall_predecessor_and_distance", "hits", "is_cover", "node_connectivity")
_BEFORE_3_7 = {"centroid": "barycenter", "tree_centroid": "centroid"}


def version_numbers(version: str) -> tuple[int, ...]:
    """The first two numbers of a version: 3 and 7 for ``3.7`` and for ``3.7rc1``."""
    parts = version.split(".")[:2]
    return tuple(int(part[: len(part) - len(part.lstrip("0123456789"))] or 0) for part in parts)


def functions(version: str) -> dict[str, str]:
    """The functions that the backend offers to a version of NetworkX, each with what it leaves to NetworkX. Before
    NetworkX 3.6, these are none."""
    if version_numbers(version) < (3, 6):
        return {}
    offered = {name: note for group in GROUPS.values() for name, note in group.items()}
    if version_numbers(version) < (3, 7):
        offered = {_BEFORE_3_7.get(name, name): note for name, note in offered.items() if name not in _SINCE_3_7}
    return offered


def get_info() -> dict[str, object]:
    """The description of the backend for NetworkX."""
    # NetworkX, which asks, is there already and knows its version.
    import networkx

    offered = functions(networkx.__version__).items()
    return {
        "backend_name": "chronograph",
        "project": "chronograph-vg",
        "package": "chronograph",
        "url": "https://yoichiozaki.github.io/chronograph/docs/networkx.html",
        "short_summary": "Native algorithms; the versions of a graph work as graphs.",
        "functions": {
            name: {"additional_docs": f"Left to NetworkX: {note}."} if note else {} for name, note in offered
        },
    }
