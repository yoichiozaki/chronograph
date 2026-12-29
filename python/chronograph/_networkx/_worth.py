"""Whether a call is worth the conversion of its graph, for ``should_run``.

``scripts/bench_networkx.py --every`` measures for every function from which call on the conversion has paid for itself,
with graphs of 25, 250 and 2,500 nodes. A function stands here if that takes more than five calls. All others are worth
it even for small graphs. Some arguments leave less to do than what was measured: :func:`worth` looks at them, too.
"""

from __future__ import annotations

from collections.abc import Mapping
from importlib.util import find_spec
from typing import Any

#: NetworkX needs less time than a call of the backend, even if the graph has been converted already.
QUICKER = frozenset(
    [
        "bidirectional_shortest_path",
        "boundary_expansion",
        "cut_size",
        "edge_boundary",
        "is_cover",
        "is_empty",
        "is_isolate",
        "is_k_regular",
        "is_matching",
        "is_maximal_matching",
        "is_partition",
        "is_perfect_matching",
        "is_regular",
        "is_simple_path",
        "local_constraint",
        "node_boundary",
        "node_expansion",
        "sets",
        "volume",
    ]
)
#: NetworkX needs less time than the conversion, but more than the call that comes after it.
LIGHT = frozenset(
    [
        "bidirectional_dijkstra",
        "bipartite_degree_centrality",
        "degree_centrality",
        "density",
        "efficiency",
        "find_cycle",
        "has_path",
        "in_degree_centrality",
        "is_arborescence",
        "is_eulerian",
        "is_tournament",
        "is_tree",
        "isolates",
        "mixing_expansion",
        "number_of_isolates",
        "number_of_selfloops",
        "out_degree_centrality",
        "score_sequence",
    ]
)
#: The same for small graphs: with fewer nodes than :data:`SMALL`, NetworkX is done sooner.
SEARCHES = frozenset(
    [
        "ancestors",
        "astar_path",
        "bfs_edges",
        "bfs_labeled_edges",
        "bfs_layers",
        "bfs_predecessors",
        "bfs_successors",
        "bfs_tree",
        "condensation",
        "connected_components",
        "descendants",
        "descendants_at_distance",
        "dfs_edges",
        "dfs_labeled_edges",
        "dfs_postorder_nodes",
        "dfs_predecessors",
        "dfs_preorder_nodes",
        "dfs_successors",
        "dfs_tree",
        "dijkstra_path_length",
        "faster_could_be_isomorphic",
        "greedy_color",
        "has_eulerian_path",
        "is_connected",
        "is_dominating_set",
        "is_semieulerian",
        "is_strongly_connected",
        "is_weakly_connected",
        "multi_source_dijkstra",
        "node_connected_component",
        "number_connected_components",
        "number_weakly_connected_components",
        "onion_layers",
        "partition_quality",
        "predecessor",
        "preferential_attachment",
        "single_source_all_shortest_paths",
        "single_source_shortest_path",
        "single_source_shortest_path_length",
        "single_target_shortest_path",
        "single_target_shortest_path_length",
        "strongly_connected_components",
        "weakly_connected_components",
    ]
)
SMALL = 250
#: Searches that are worth it for small graphs, too, but not if they end early.
LONG_SEARCHES = frozenset(
    [
        "astar_path_length",
        "dijkstra_predecessor_and_distance",
        "multi_source_dijkstra_path",
        "multi_source_dijkstra_path_length",
        "single_source_dijkstra",
        "single_source_dijkstra_path",
        "single_source_dijkstra_path_length",
    ]
)
#: NetworkX has NumPy and SciPy do these, which are quicker for all but small graphs. Without them it cannot.
ARRAYS = frozenset(
    [
        "effective_graph_resistance",
        "estrada_index",
        "kemeny_constant",
        "number_of_spanning_trees",
        "subgraph_centrality",
    ]
)
_HAS_ARRAYS = all(find_spec(name) is not None for name in ("numpy", "scipy"))


def worth(name: str, graphs: list[Any], given: Mapping[str, Any], few: str = "") -> bool | str:
    """Whether a call of a function with the arguments ``given`` is worth the conversion of its graphs, or why not.
    ``few`` is the argument that limits the answer to some nodes, if there is one."""
    graph = graphs[0]
    if any(len(other) != len(graph) for other in graphs):
        return "NetworkX sees at once that the graphs differ"
    if given.get("e") is not None or given.get("sp") is not None:
        return "the distances are given, and little is left to do"
    if few and given[few] is not None:
        return "NetworkX looks at a few nodes, the backend at all"
    pairs = given.get("ebunch")
    # (For the distances in it, NetworkX first looks for all shortest paths.)
    if pairs is not None and (name != "common_neighbor_centrality" or given["alpha"] == 1) and len(pairs) < len(graph):
        return "NetworkX looks at a few pairs, the backend at the whole graph"
    if name in QUICKER:
        return "NetworkX needs less time than a call of the backend"
    if name in ARRAYS and _HAS_ARRAYS:
        return "NumPy and SciPy, which NetworkX uses, need less time"
    search, light = name in SEARCHES, name in LIGHT
    if name in ("shortest_path", "shortest_path_length") and given["method"] == "dijkstra":
        ends = (given["source"] is not None) + (given["target"] is not None)
        # Two searches meet between two nodes, but the one that looks for a distance with weights.
        light = ends == 2 and (name == "shortest_path" or given["weight"] is None)
        search = ends > 0 and not light
    elif name == "closeness_centrality":
        search = given["u"] is not None
    elif name == "eccentricity":
        search = given["v"] is not None and given["v"] in graph
    elif search or name in LONG_SEARCHES:
        light = any(given.get(limit) is not None for limit in ("cutoff", "depth_limit", "distance"))
    elif name in ("all_simple_paths", "all_simple_edge_paths"):
        # (With every edge that a path can be longer, there are many times as many.)
        light = given["cutoff"] is not None and given["cutoff"] < 4
    elif name in ("conductance", "edge_expansion", "normalized_cut_size"):
        light = given["T"] is not None
    if search and len(graph) < SMALL:
        return "NetworkX needs less time for a small graph"
    if light and not _converted(graph):
        return "the conversion of the graph takes longer than the function"
    return True


def _converted(graph: Any) -> bool:
    cache = getattr(graph, "__networkx_cache__", None)
    return bool(cache and cache.get("backends", {}).get("chronograph"))
