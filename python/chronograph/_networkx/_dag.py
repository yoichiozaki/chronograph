"""Directed acyclic graphs."""

from __future__ import annotations

import heapq
from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._native import _TopologicalSorts
from chronograph._networkx._graph import Graph
from chronograph._networkx._offer import VERSION, anything, offer

_CYCLE = "Graph contains a cycle or graph changed during iteration"


def _directed(G: Graph) -> None:
    if not G.is_directed():
        raise nx.NetworkXError("Topological sort not defined on undirected graphs.")


@offer()
def descendants(G: Graph, source: Any) -> set[Any]:
    return {node for _, node in G.lists.bfs_edges(G.neighbor_place(source))}


@offer()
def ancestors(G: Graph, source: Any) -> set[Any]:
    return {node for _, node in G.lists.bfs_edges(G.neighbor_place(source), reverse=True)}


@offer()
def has_cycle(G: Graph) -> bool:
    _directed(G)
    return not G.lists.topological_generations()[1]


@offer()
def is_directed_acyclic_graph(G: Graph) -> bool:
    return G.is_directed() and not has_cycle(G)


@offer()
def topological_generations(G: Graph) -> Iterator[list[Any]]:
    _directed(G)
    generations, complete = G.lists.topological_generations()
    for generation in generations:
        yield G.lists.nodes(generation)
    if not complete:
        raise nx.NetworkXUnfeasible(_CYCLE)


@offer()
def topological_sort(G: Graph) -> Iterator[Any]:
    for generation in topological_generations(G):
        yield from generation


def _ranks(nodes: list[Any]) -> list[int] | None:
    """The places of the nodes in their order, None unless they are strings or integers and nothing else."""
    kinds = {type(node) for node in nodes}
    if len(kinds) > 1 or not kinds <= {int, str}:
        return None
    ranks = [0] * len(nodes)
    for rank, place in enumerate(sorted(range(len(nodes)), key=nodes.__getitem__)):
        ranks[place] = rank
    return ranks


@offer()
def lexicographical_topological_sort(G: Graph, key: Any = None) -> Iterator[Any]:
    _directed(G)
    nodes = G.nodes
    ranks = _ranks(nodes) if key is None else None
    if ranks is not None:
        order, complete = G.lists.topological_order(ranks)
        yield from G.lists.nodes(order)
        if not complete:
            raise nx.NetworkXUnfeasible(_CYCLE)
        return

    # The nodes can compare in any way or not at all, and the key can be any function: NetworkX asks for it, and
    # compares, when a node can come next, and so does this.
    def entry(place: int) -> tuple[Any, int]:
        node = nodes[place]
        return node if key is None else key(node), place

    left = [0] * len(nodes)
    for _, v, _, _ in G.lists.edges():
        left[v] += 1
    waiting = sum(count > 0 for count in left)
    ready = [entry(place) for place, count in enumerate(left) if count == 0]
    heapq.heapify(ready)
    while ready:
        _, place = heapq.heappop(ready)
        for child in G.lists.neighbor_places(place):
            left[child] -= 1
            if left[child] == 0:
                waiting -= 1
                try:
                    heapq.heappush(ready, entry(child))
                except TypeError as err:
                    advice = "Consider using `key=` parameter to resolve ambiguities in the sort order."
                    raise TypeError(advice if VERSION >= (3, 7) else f"{err}\n{advice}") from err
        yield nodes[place]
    if waiting:
        raise nx.NetworkXUnfeasible(_CYCLE)


@offer()
def is_aperiodic(G: Graph) -> bool:
    if not G.is_directed():
        raise nx.NetworkXError("is_aperiodic not defined for undirected graphs")
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Graph has no nodes.")
    if len(G.lists.strong_components()) != 1:
        raise nx.NetworkXError("Graph is not strongly connected.")
    return G.lists.period() == 1


def _longest(G: Graph, weight: Any, default_weight: Any, topo_order: Any) -> list[int]:
    """The places of the longest path."""
    if G.is_multigraph():
        raise NotImplementedError("of parallel edges the longest one counts")
    costs = G.costs(weight, default_weight)
    if topo_order is None:
        generations, complete = G.lists.topological_generations()
        if not complete:
            raise nx.NetworkXUnfeasible(_CYCLE)
        order = [place for generation in generations for place in generation]
    else:
        order = _in_order(G, topo_order)
    path = G.lists.longest_path(costs, order)
    assert path is not None
    return path


def _in_order(G: Graph, nodes: Any) -> list[int]:
    """The places of the nodes in an order in which each of them comes behind those that lead to it."""
    order: dict[int, None] = {}
    for node in nodes:
        place = G.place(node)
        for before in G.lists.neighbor_places(place, True):
            if before not in order:
                raise KeyError(G.nodes[before])
        order[place] = None
    if not order:
        max(order)  # This is the error of NetworkX for an order without nodes.
    return list(order)


@offer(once="topo_order")
def dag_longest_path(G: Graph, weight: Any = "weight", default_weight: Any = 1, topo_order: Any = None) -> list[Any]:
    return G.lists.nodes(_longest(G, weight, default_weight, topo_order)) if len(G) else []


@offer()
def dag_longest_path_length(G: Graph, weight: Any = "weight", default_weight: Any = 1) -> Any:
    if not len(G):
        return 0
    path = _longest(G, weight, default_weight, None)
    length: Any = 0
    for cost in G.lists.costs_along(G.costs(weight, default_weight), path) or ():
        length += cost
    return length


@offer()
def transitive_reduction(G: Graph) -> Any:
    if not is_directed_acyclic_graph(G):
        raise nx.NetworkXError("Directed Acyclic Graph required for transitive_reduction")
    TR = nx.DiGraph()
    TR.add_nodes_from(G)
    library = G.library()
    from chronograph.algorithms import transitive_reduction as reduction

    kept = reduction(library.snapshot)
    TR.add_edges_from((library.node(u), library.node(v)) for u, v, _ in kept.edges())
    return TR


@offer()
def all_topological_sorts(G: Graph) -> Iterator[list[Any]]:
    for order in _TopologicalSorts(G.lists):
        if order is None:
            raise nx.NetworkXUnfeasible("Graph contains a cycle.")
        yield order


# --- separation ---------------------------------------------------------------------------------------


def _group(G: Graph, value: Any) -> Any:
    return {value} if value in G else value


@offer(x=anything, y=anything)
def is_d_separator(G: Graph, x: Any, y: Any, z: Any) -> bool:
    try:
        x, y, z = _group(G, x), _group(G, y), _group(G, z)
        if common := x & y or x & z or y & z:
            raise nx.NetworkXError(f"The sets are not disjoint, with intersection {common}")
        if strange := (x | y | z) - set(G):
            raise nx.NodeNotFound(f"The node(s) {strange} are not found in G")
    except TypeError:
        raise nx.NodeNotFound("One of x, y, or z is not a node or a set of nodes in G") from None
    _acyclic(G)
    library = G.library()
    return alg.is_d_separator(library.snapshot, library.ids(G, x), library.ids(G, y), library.ids(G, z))


def _acyclic(G: Graph) -> None:
    if not G.lists.topological_generations()[1]:
        raise nx.NetworkXError("graph should be directed acyclic")


def _groups(G: Graph, x: Any, y: Any, included: Any, restricted: Any, names: str) -> tuple[Any, Any, Any, Any]:
    try:
        x, y = _group(G, x), _group(G, y)
        included = set() if included is None else _group(G, included)
        restricted = set(G) if restricted is None else _group(G, restricted)
        if strange := (x | y | included | restricted) - set(G):
            raise nx.NodeNotFound(f"The node(s) {strange} are not found in G")
    except TypeError:
        raise nx.NodeNotFound(f"One of {names} is not a node or set of nodes in G") from None
    return x, y, included, restricted


@offer(x=anything, y=anything)
def find_minimal_d_separator(
    G: Graph, x: Any, y: Any, *, included: Any = None, restricted: Any = None
) -> set[Any] | None:
    _acyclic(G)
    x, y, included, restricted = _groups(G, x, y, included, restricted, "x, y, included or restricted")
    if not included <= restricted:
        raise nx.NetworkXError(f"Included nodes {included} must be in restricted nodes {restricted}")
    if common := x & y or x & included or y & included:
        raise nx.NetworkXError(f"The sets x, y, included are not disjoint. Overlap: {common}")
    library = G.library()
    found = alg.find_minimal_d_separator(
        library.snapshot,
        library.ids(G, x),
        library.ids(G, y),
        included=library.ids(G, included),
        restricted=library.ids(G, restricted),
    )
    return None if found is None else set(library.nodes(found))


@offer(x=anything, y=anything)
def is_minimal_d_separator(G: Graph, x: Any, y: Any, z: Any, *, included: Any = None, restricted: Any = None) -> bool:
    _acyclic(G)
    names = "x, y, z, included or restricted"
    try:
        z = _group(G, z)
    except TypeError:
        raise nx.NodeNotFound(f"One of {names} is not a node or set of nodes in G") from None
    x, y, included, restricted = _groups(G, x, y, included, restricted, names)
    if not included <= z:
        raise nx.NetworkXError(f"Included nodes {included} must be in proposed separating set z {x}")
    if not z <= restricted:
        raise nx.NetworkXError(f"Separating set {z} must be contained in restricted set {restricted}")
    if common := x & y or x & z or y & z:
        raise nx.NetworkXError(f"The sets are not disjoint, with intersection {common}")
    library = G.library()
    return alg.is_minimal_d_separator(
        library.snapshot,
        library.ids(G, x),
        library.ids(G, y),
        library.ids(G, z),
        included=library.ids(G, included),
        restricted=library.ids(G, restricted),
    )
