"""Whether a call is worth the conversion of its graph, for ``should_run``.

``scripts/bench_networkx.py --every`` measures for every function from which call on the conversion has paid for itself,
with graphs of 25, 250 and 2,500 nodes. A function stands here if that takes more than five calls. All others are worth
it even for small graphs.
"""

from __future__ import annotations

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
        "node_connectivity",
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


def worth(name: str, graph: Any) -> bool | str:
    """Whether the call of a function is worth the conversion of ``graph``, or why not."""
    if name in QUICKER:
        return "NetworkX needs less time than a call of the backend"
    if name in ARRAYS and _HAS_ARRAYS:
        return "NumPy and SciPy, which NetworkX uses, need less time"
    if name in SEARCHES and len(graph) < SMALL:
        return "NetworkX needs less time for a small graph"
    if name in LIGHT and not _converted(graph):
        return "the conversion of the graph takes longer than the function"
    return True


def _converted(graph: Any) -> bool:
    cache = getattr(graph, "__networkx_cache__", None)
    return bool(cache and cache.get("backends", {}).get("chronograph"))
