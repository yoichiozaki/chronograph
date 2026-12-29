"""Cliques, cycles, and walks along edges."""

from __future__ import annotations

from collections import defaultdict
from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._native import _Cliques, _Cycles
from chronograph._networkx._graph import Graph
from chronograph._networkx._offer import a_list, absent, anything, missing, offer, or_none, whole_number
from chronograph._networkx._structure import eulerian, has_eulerian_path

# --- cliques ------------------------------------------------------------------------------------------


def _cliques(G: Graph, nodes: Any) -> Iterator[list[Any]]:
    places = [G.find(node) for node in nodes or ()]
    known = [place for place in places if place is not None]
    cliques = _Cliques.of(G.lists, known) if len(known) == len(places) else None
    if cliques is None:
        raise ValueError(f"The given `nodes` {nodes} do not form a clique")
    return cliques


@offer(nodes=or_none(a_list))
def find_cliques(G: Graph, nodes: Any = None) -> Iterator[list[Any]]:
    if len(G):
        yield from _cliques(G, nodes)


@offer(nodes=or_none(a_list))
def find_cliques_recursive(G: Graph, nodes: Any = None) -> Iterator[list[Any]]:
    return _cliques(G, nodes) if len(G) else iter([])


def _undirected(G: Graph) -> None:
    if G.is_directed():
        raise nx.NetworkXNotImplemented("not implemented for directed type")


@offer(cliques=absent("the backend finds the cliques itself"), few="nodes")
def node_clique_number(G: Graph, nodes: Any = None, cliques: Any = None, separate_nodes: Any = False) -> Any:
    if nodes is None:
        _undirected(G)
        return defaultdict(int, zip(G, G.lists.clique_sizes()[0], strict=True))
    if nodes in G:
        _undirected(G)
        return G.lists.largest_cliques([G.place(nodes)])[0]
    nodes = list(nodes)
    for node in nodes:
        missing([node], G, "Source {} is not in G")
        _undirected(G)
    return dict(zip(nodes, G.lists.largest_cliques([G.place(node) for node in nodes]), strict=True))


@offer()
def chordal_graph_cliques(G: Graph) -> Iterator[frozenset[Any]]:
    if G.is_directed() or G.is_multigraph() or G.loop_count():
        raise NotImplementedError("the library takes simple graphs without self-loops")
    library = G.library()
    if not alg.is_chordal(library.snapshot):
        raise NotImplementedError("the graph is not chordal, which NetworkX does not always notice")
    return (frozenset(library.nodes(clique)) for clique in alg.chordal_graph_cliques(library.snapshot))


# --- cycles -------------------------------------------------------------------------------------------


@offer(length_bound=or_none(whole_number))
def simple_cycles(G: Graph, length_bound: Any = None) -> Iterator[list[Any]]:
    if length_bound is not None and length_bound < 0:
        raise ValueError("length bound must be non-negative")
    yield from _Cycles(G.lists, None if length_bound is None else min(length_bound, len(G)))


@offer()
def cycle_basis(G: Graph, root: Any = None) -> list[list[Any]]:
    if len(G) == 0:
        return []
    return G.lists.cycle_basis(None if root is None else G.place(root))


# --- edges --------------------------------------------------------------------------------------------


def _followed(G: Graph, goal: str, nodes: list[int], orientation: Any) -> list[tuple[Any, ...]] | None:
    if not G.is_directed() or orientation in (None, "original"):
        along = "out"
    elif orientation == "reverse":
        along = "in"
    elif orientation == "ignore":
        along = "both"
    else:
        raise nx.NetworkXError("invalid orientation argument.")
    keys = G.edge_keys() if G.is_multigraph() else None
    return G.lists.follow(goal, nodes, along, keys, labeled=orientation is not None)


@offer(source=anything)
def find_cycle(G: Graph, source: Any = None, orientation: Any = None) -> list[tuple[Any, ...]]:
    nodes: list[int] = []
    error: Exception = nx.NetworkXNoCycle("No cycle found.")
    try:
        for place in G.each_of(source):
            nodes.append(place)
    except nx.NetworkXError as err:
        # NetworkX looks for a cycle from the nodes before it first.
        error = err
    cycle = _followed(G, "cycle", nodes, orientation) if nodes else None
    if cycle is None:
        raise error
    return cycle


@offer(source=anything)
def edge_dfs(G: Graph, source: Any = None, orientation: Any = None) -> Iterator[tuple[Any, ...]]:
    if nodes := G.bunch(source):
        yield from _followed(G, "dfs", nodes, orientation) or ()


@offer(source=anything)
def edge_bfs(G: Graph, source: Any = None, orientation: Any = None) -> Iterator[tuple[Any, ...]]:
    if nodes := G.bunch(source):
        yield from _followed(G, "bfs", nodes, orientation) or ()


def _walk(G: Graph, source: int, keys: Any) -> list[tuple[Any, ...]]:
    return G.lists.euler_walk(source, G.edge_keys() if G.is_multigraph() and keys else None)


def _strange(G: Graph, source: Any) -> None:
    if source is not None and source not in G:
        raise NotImplementedError("NetworkX has no error for a source that is no node")


@offer()
def eulerian_circuit(G: Graph, source: Any = None, keys: Any = False) -> Iterator[tuple[Any, ...]]:
    _strange(G, source)

    def circuit() -> Iterator[tuple[Any, ...]]:
        if not eulerian(G):
            raise nx.NetworkXError("G is not Eulerian.")
        yield from _walk(G, 0 if source is None else G.place(source), keys)

    return circuit()


@offer()
def eulerian_path(G: Graph, source: Any = None, keys: Any = False) -> Iterator[tuple[Any, ...]]:
    _strange(G, source)

    def path() -> Iterator[tuple[Any, ...]]:
        if not has_eulerian_path(G, source):
            raise nx.NetworkXError("Graph has no Eulerian paths.")
        start = 0 if source is None else G.place(source)
        around = eulerian(G)
        if G.is_directed():
            if not around:
                # NetworkX walks from the end along edges that it has turned around.
                out, inc = G.lists.degrees(None, "out"), G.lists.degrees(None, "in")
                start = next(place for place in range(len(G)) if inc[place] > out[place])
            yield from _walk(G, start, keys)
            return
        if source is None and not around:
            start = next(place for place, degree in enumerate(G.lists.degrees()) if degree % 2)
        for u, v, *key in reversed(_walk(G, start, keys)):
            yield (v, u, *key)

    return path()
