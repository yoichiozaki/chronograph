"""Components, and what disconnects them."""

from __future__ import annotations

from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph._networkx._graph import Graph
from chronograph._networkx._offer import absent, offer

_any_root = absent("NetworkX looks at another part of the graph with a root")


def _null(G: Graph) -> None:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Connectivity is undefined for the null graph.")


# --- connected ----------------------------------------------------------------------------------------


@offer()
def connected_components(G: Graph) -> Iterator[set[Any]]:
    yield from G.lists.components()


@offer()
def number_connected_components(G: Graph) -> int:
    return G.lists.component_count()


@offer()
def is_connected(G: Graph) -> bool:
    _null(G)
    return G.lists.component_size(0) == len(G)


@offer()
def node_connected_component(G: Graph, n: Any) -> set[Any]:
    return G.lists.component(G.place(n))


@offer()
def weakly_connected_components(G: Graph) -> Iterator[set[Any]]:
    yield from G.lists.components()


@offer()
def number_weakly_connected_components(G: Graph) -> int:
    return G.lists.component_count()


@offer()
def is_weakly_connected(G: Graph) -> bool:
    _null(G)
    return G.lists.component_size(0) == len(G)


# --- strongly connected -------------------------------------------------------------------------------


@offer()
def strongly_connected_components(G: Graph) -> Iterator[set[Any]]:
    for part in G.lists.strong_components():
        yield set(G.lists.nodes(part))


@offer(source=absent("NetworkX leaves out nodes of a component with a source"))
def kosaraju_strongly_connected_components(G: Graph, source: Any = None) -> Iterator[set[Any]]:
    for part in G.lists.kosaraju_components():
        yield set(G.lists.nodes(part))


@offer()
def number_strongly_connected_components(G: Graph) -> int:
    return len(G.lists.strong_components())


@offer()
def is_strongly_connected(G: Graph) -> bool:
    _null(G)
    return len(G.lists.strong_components()) == 1


def _attracting(G: Graph) -> list[list[int]]:
    """The strong components that no edge leaves, as places."""
    parts = G.lists.strong_components()
    own = [0] * len(G)
    for number, part in enumerate(parts):
        for place in part:
            own[place] = number
    left = {own[u] for u, v, _, _ in G.lists.edges() if own[u] != own[v]}
    return [part for number, part in enumerate(parts) if number not in left]


@offer()
def attracting_components(G: Graph) -> Iterator[set[Any]]:
    for part in _attracting(G):
        yield set(G.lists.nodes(part))


@offer()
def number_attracting_components(G: Graph) -> int:
    return len(_attracting(G))


@offer()
def is_attracting_component(G: Graph) -> bool:
    parts = _attracting(G)
    return len(parts) == 1 and len(parts[0]) == len(G)


@offer()
def is_semiconnected(G: Graph) -> bool:
    _null(G)
    if G.lists.component_size(0) != len(G):
        return False
    # The components come in an order in which edges only lead back. A path through all of them has to lead
    # from each to the one before.
    parts = G.lists.strong_components()
    own = [0] * len(G)
    for number, part in enumerate(parts):
        for place in part:
            own[place] = number
    steps = {own[u] for u, v, _, _ in G.lists.edges() if own[u] == own[v] + 1}
    return len(steps) == len(parts) - 1


@offer()
def condensation(G: Graph, scc: Any = None) -> Any:
    parts: Any = strongly_connected_components(G) if scc is None else scc
    mapping: dict[Any, int] = {}
    members: dict[int, Any] = {}
    C = nx.DiGraph()
    C.graph["mapping"] = mapping
    if len(G) == 0:
        return C
    for number, part in enumerate(parts):
        members[number] = part
        mapping.update((node, number) for node in part)
    if not members:
        raise NotImplementedError("NetworkX has no error for nodes without components")
    C.add_nodes_from(range(len(members)))
    nodes = G.nodes
    edges = ((mapping[nodes[u]], mapping[nodes[v]]) for u, v, _, _ in G.lists.edges())
    C.add_edges_from((u, v) for u, v in edges if u != v)
    nx.set_node_attributes(C, members, "members")
    return C


# --- biconnected --------------------------------------------------------------------------------------


@offer()
def biconnected_component_edges(G: Graph) -> Iterator[list[tuple[Any, Any]]]:
    yield from G.lists.biconnected_edges()


@offer()
def biconnected_components(G: Graph) -> Iterator[set[Any]]:
    for edges in G.lists.biconnected_edges():
        yield {node for edge in edges for node in edge}


@offer()
def is_biconnected(G: Graph) -> bool:
    parts = G.lists.biconnected_edges()
    return len(parts) == 1 and len({node for edge in parts[0] for node in edge}) == len(G)


@offer()
def articulation_points(G: Graph) -> Iterator[Any]:
    yield from G.lists.articulation_points()


@offer(root=_any_root)
def bridges(G: Graph, root: Any = None) -> Iterator[tuple[Any, Any]]:
    yield from G.lists.bridges()


@offer(root=_any_root)
def has_bridges(G: Graph, root: Any = None) -> bool:
    return bool(G.lists.bridges())
