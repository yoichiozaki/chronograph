"""Breadth-first and depth-first searches."""

from __future__ import annotations

import itertools
import warnings
from collections import defaultdict
from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph._networkx._graph import Graph
from chronograph._networkx._offer import VERSION, number, offer, unsorted, whole

Edge = tuple[Any, Any]


@offer(sort_neighbors=unsorted)
def bfs_edges(
    G: Graph, source: Any, reverse: Any = False, depth_limit: Any = None, sort_neighbors: Any = None
) -> Iterator[Edge]:
    place = G.neighbor_place(source)
    yield from G.lists.bfs_edges(place, whole(depth_limit), reverse=bool(reverse))


@offer(sort_neighbors=unsorted)
def bfs_tree(G: Graph, source: Any, reverse: Any = False, depth_limit: Any = None, sort_neighbors: Any = None) -> Any:
    tree = nx.DiGraph()
    tree.add_node(source)
    tree.add_edges_from(bfs_edges(G, source, reverse, depth_limit))
    return tree


@offer(sort_neighbors=unsorted)
def bfs_predecessors(G: Graph, source: Any, depth_limit: Any = None, sort_neighbors: Any = None) -> Iterator[Edge]:
    if VERSION >= (3, 7):
        warnings.warn(
            "\n\nbfs_predecessors is deprecated and will be removed in NetworkX 3.9\n"
            "Use ``(t, s) for (s, t) in bfs_edges`` instead",
            category=DeprecationWarning,
            stacklevel=2,
        )
    for parent, child in bfs_edges(G, source, depth_limit=depth_limit):
        yield child, parent


@offer(sort_neighbors=unsorted)
def bfs_successors(
    G: Graph, source: Any, depth_limit: Any = None, sort_neighbors: Any = None
) -> Iterator[tuple[Any, list[Any]]]:
    parent = source
    children: list[Any] = []
    for node, child in bfs_edges(G, source, depth_limit=depth_limit):
        if node != parent:
            yield parent, children
            parent, children = node, []
        children.append(child)
    yield parent, children


@offer()
def bfs_layers(G: Graph, sources: Any) -> Iterator[list[Any]]:
    if sources in G:
        sources = [sources]
    # The order of a set, as in NetworkX.
    first = list(set(sources))
    for source in first:
        if source not in G:
            raise nx.NetworkXError(f"The node {source} is not in the graph.")
    yield from G.lists.bfs_layers([G.place(source) for source in first])


@offer()
def bfs_labeled_edges(G: Graph, sources: Any) -> Iterator[tuple[Any, Any, str]]:
    if sources in G:
        sources = [sources]
    sources = list(dict.fromkeys(sources))
    places = [place for source in sources if (place := G.find(source)) is not None]
    edges = G.lists.bfs_labeled_edges(places)
    if len(places) == len(sources):
        yield from edges
        return
    # NetworkX notices what is no node when it is the turn of it. The edges of the sources come first, in their order.
    before = set(itertools.takewhile(G.__contains__, sources))
    yield from itertools.takewhile(lambda edge: edge[0] in before, edges)
    raise KeyError(sources[len(before)])


@offer(distance=number)
def descendants_at_distance(G: Graph, source: Any, distance: Any) -> set[Any]:
    if source not in G:
        raise nx.NetworkXError(f"The node {source} is not in the graph.")
    layers = G.lists.hops(G.place(source), whole(distance))
    return {node for node, hops in layers.items() if hops == distance}


def _dfs(G: Graph, source: Any, depth_limit: Any) -> tuple[int | None, int | None]:
    """The arguments of a native search; the root counts as one level."""
    limit = None if depth_limit is None else whole(depth_limit)
    return None if source is None else G.neighbor_place(source), limit


@offer(sort_neighbors=unsorted)
def dfs_edges(G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None) -> Iterator[Edge]:
    yield from G.lists.dfs_edges(*_dfs(G, source, depth_limit))


@offer(sort_neighbors=unsorted)
def dfs_tree(G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None) -> Any:
    tree = nx.DiGraph()
    tree.add_nodes_from(G if source is None else [source])
    tree.add_edges_from(dfs_edges(G, source, depth_limit))
    return tree


@offer(sort_neighbors=unsorted)
def dfs_predecessors(
    G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None
) -> dict[Any, Any]:
    return {child: parent for parent, child in dfs_edges(G, source, depth_limit)}


@offer(sort_neighbors=unsorted)
def dfs_successors(
    G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None
) -> dict[Any, list[Any]]:
    children = defaultdict(list)
    for parent, child in dfs_edges(G, source, depth_limit):
        children[parent].append(child)
    return dict(children)


@offer(sort_neighbors=unsorted)
def dfs_labeled_edges(
    G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None
) -> Iterator[tuple[Any, Any, str]]:
    if source is not None and source not in G:
        # NetworkX comes by the node before it finds out.
        yield source, source, "forward"
    yield from G.lists.dfs_labeled_edges(*_dfs(G, source, depth_limit))


@offer(sort_neighbors=unsorted)
def dfs_preorder_nodes(
    G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None
) -> Iterator[Any]:
    def nodes() -> Iterator[Any]:
        if source is not None and source not in G:
            yield source
        yield from G.lists.dfs_nodes(*_dfs(G, source, depth_limit))

    return nodes()


@offer(sort_neighbors=unsorted)
def dfs_postorder_nodes(
    G: Graph, source: Any = None, depth_limit: Any = None, *, sort_neighbors: Any = None
) -> Iterator[Any]:
    def nodes() -> Iterator[Any]:
        yield from G.lists.dfs_nodes(*_dfs(G, source, depth_limit), post=True)

    return nodes()
