"""Shortest paths and simple paths."""

from __future__ import annotations

import itertools
import math
from collections import defaultdict
from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph._errors import InvalidValueError
from chronograph._native import _CheapestPaths, _Costs, _Shortest, _SimplePaths
from chronograph._networkx._graph import Graph
from chronograph._networkx._offer import VERSION, attribute, missing, offer, whole

Path = list[Any]


# --- the fewest edges ---------------------------------------------------------------------------------


@offer()
def single_source_shortest_path_length(G: Graph, source: Any, cutoff: Any = None) -> dict[Any, int]:
    if source not in G:
        raise nx.NodeNotFound(f"Source {source} is not in G")
    return G.lists.hops(G.place(source), whole(cutoff))


@offer()
def single_target_shortest_path_length(G: Graph, target: Any, cutoff: Any = None) -> dict[Any, int]:
    if target not in G:
        raise nx.NodeNotFound(f"Target {target} is not in G")
    return G.lists.hops(G.place(target), whole(cutoff), reverse=True)


@offer()
def all_pairs_shortest_path_length(G: Graph, cutoff: Any = None) -> Iterator[tuple[Any, dict[Any, int]]]:
    for place, node in enumerate(G):
        yield node, G.lists.hops(place, whole(cutoff))


@offer()
def bidirectional_shortest_path(G: Graph, source: Any, target: Any) -> Path:
    missing([source], G, "Source {} is not in G")
    missing([target], G, "Target {} is not in G")
    path = G.lists.hop_path(G.place(source), G.place(target))
    if path is None:
        raise nx.NetworkXNoPath(f"No path between {source} and {target}.")
    return path


@offer()
def single_source_shortest_path(G: Graph, source: Any, cutoff: Any = None) -> dict[Any, Path]:
    if source not in G:
        raise nx.NodeNotFound(f"Source {source} not in G")
    return G.lists.hop_paths(G.place(source), whole(cutoff))


@offer()
def single_target_shortest_path(G: Graph, target: Any, cutoff: Any = None) -> dict[Any, Path]:
    if target not in G:
        raise nx.NodeNotFound(f"Target {target} not in G")
    return G.lists.hop_paths(G.place(target), whole(cutoff), reverse=True)


@offer()
def all_pairs_shortest_path(G: Graph, cutoff: Any = None) -> Iterator[tuple[Any, dict[Any, Path]]]:
    for place, node in enumerate(G):
        yield node, G.lists.hop_paths(place, whole(cutoff))


@offer()
def predecessor(G: Graph, source: Any, target: Any = None, cutoff: Any = None, return_seen: Any = None) -> Any:
    if source not in G:
        raise nx.NodeNotFound(f"Source {source} not in G")
    # NetworkX looks at a layer before it compares.
    limit = max(1, math.ceil(cutoff)) if cutoff and cutoff != math.inf else None
    found, hops = G.lists.hop_predecessors(G.place(source), limit)
    if target is None:
        return (found, hops) if return_seen else found
    if target not in found:
        return ([], -1) if return_seen else []
    return (found[target], hops[target]) if return_seen else found[target]


@offer()
def has_path(G: Graph, source: Any, target: Any) -> bool:
    try:
        bidirectional_shortest_path(G, source, target)
    except nx.NetworkXNoPath:
        return False
    return True


# --- the method of Dijkstra ---------------------------------------------------------------------------


def _contradiction(*message: str) -> ValueError:
    return ValueError(*(message or ("Contradictory paths found:", "negative weights?")))


@offer(weight=attribute)
def multi_source_dijkstra(
    G: Graph, sources: Any, target: Any = None, cutoff: Any = None, weight: Any = "weight"
) -> Any:
    if not sources:
        raise ValueError("sources must not be empty")
    missing(sources, G, "Node {} not found in graph")
    if target in sources:
        return 0, [target]
    places = [G.place(source) for source in sources]
    costs = G.costs(weight)
    if costs.negative and len(places) > 1:
        raise NotImplementedError("NetworkX makes no paths from several sources with negative weights")
    if target is None:
        try:
            return G.lists.distances_and_paths(costs, places, cutoff)
        except InvalidValueError:
            raise _contradiction() from None
    found = _nearest(G, costs, places, target, cutoff)
    if found is None:
        raise nx.NetworkXNoPath(f"No path to {target}.")
    return found


def _nearest(G: Graph, costs: _Costs, places: list[int], target: Any, cutoff: Any = None) -> tuple[Any, Path] | None:
    """The distance of ``target`` and a path to it, None if there is none."""
    if target in G:
        try:
            return G.lists.nearest(costs, places, G.place(target), cutoff)
        except InvalidValueError:
            raise _contradiction() from None
    if costs.negative:
        # NetworkX looks for it everywhere, and can come by a contradiction.
        _distances(G, places, cutoff, costs)
    return None


@offer(weight=attribute)
def multi_source_dijkstra_path(G: Graph, sources: Any, cutoff: Any = None, weight: Any = "weight") -> dict[Any, Path]:
    paths: dict[Any, Path] = multi_source_dijkstra(G, sources, cutoff=cutoff, weight=weight)[1]
    return paths


@offer(weight=attribute)
def multi_source_dijkstra_path_length(
    G: Graph, sources: Any, cutoff: Any = None, weight: Any = "weight"
) -> dict[Any, Any]:
    if not sources:
        raise ValueError("sources must not be empty")
    missing(sources, G, "Node {} not found in graph")
    return _distances(G, [G.place(source) for source in sources], cutoff, G.costs(weight))


def _distances(G: Graph, places: list[int], cutoff: Any, costs: _Costs, reverse: bool = False) -> dict[Any, Any]:
    try:
        return G.lists.distances(costs, places, cutoff, reverse=reverse)
    except InvalidValueError:
        raise _contradiction() from None


@offer(weight=attribute)
def single_source_dijkstra(
    G: Graph, source: Any, target: Any = None, cutoff: Any = None, weight: Any = "weight"
) -> Any:
    return multi_source_dijkstra(G, {source}, target, cutoff, weight)


@offer(weight=attribute)
def single_source_dijkstra_path(G: Graph, source: Any, cutoff: Any = None, weight: Any = "weight") -> dict[Any, Path]:
    return multi_source_dijkstra_path(G, {source}, cutoff, weight)


@offer(weight=attribute)
def single_source_dijkstra_path_length(
    G: Graph, source: Any, cutoff: Any = None, weight: Any = "weight"
) -> dict[Any, Any]:
    return multi_source_dijkstra_path_length(G, {source}, cutoff, weight)


@offer(weight=attribute)
def dijkstra_path(G: Graph, source: Any, target: Any, weight: Any = "weight") -> Path:
    path: Path = single_source_dijkstra(G, source, target, weight=weight)[1]
    return path


@offer(weight=attribute)
def dijkstra_path_length(G: Graph, source: Any, target: Any, weight: Any = "weight") -> Any:
    missing([source], G, "Node {} not found in graph")
    if source == target:
        return 0
    found = _nearest(G, G.costs(weight), [G.place(source)], target)
    if found is None:
        raise nx.NetworkXNoPath(f"Node {target} not reachable from {source}")
    return found[0]


@offer(weight=attribute)
def dijkstra_predecessor_and_distance(
    G: Graph, source: Any, cutoff: Any = None, weight: Any = "weight"
) -> tuple[dict[Any, list[Any]], dict[Any, Any]]:
    missing([source], G, "Node {} is not found in the graph")
    try:
        return G.lists.cost_predecessors(G.costs(weight), G.place(source), cutoff)
    except InvalidValueError:
        raise _contradiction() from None


@offer(weight=attribute)
def all_pairs_dijkstra(G: Graph, cutoff: Any = None, weight: Any = "weight") -> Iterator[Any]:
    G.costs(weight)

    def pairs() -> Iterator[Any]:
        for node in G:
            yield node, single_source_dijkstra(G, node, cutoff=cutoff, weight=weight)

    return pairs()


@offer(weight=attribute)
def all_pairs_dijkstra_path(G: Graph, cutoff: Any = None, weight: Any = "weight") -> Iterator[Any]:
    G.costs(weight)

    def pairs() -> Iterator[Any]:
        for node in G:
            yield node, single_source_dijkstra_path(G, node, cutoff, weight)

    return pairs()


@offer(weight=attribute)
def all_pairs_dijkstra_path_length(G: Graph, cutoff: Any = None, weight: Any = "weight") -> Iterator[Any]:
    costs = G.costs(weight)

    def pairs() -> Iterator[Any]:
        for place, node in enumerate(G):
            yield node, _distances(G, [place], cutoff, costs)

    return pairs()


@offer(weight=attribute)
def bidirectional_dijkstra(G: Graph, source: Any, target: Any, weight: Any = "weight") -> tuple[Any, Path]:
    missing([source], G, "Source {} is not in G")
    missing([target], G, "Target {} is not in G")
    if source == target:
        return 0, [source]
    try:
        found = G.lists.cost_path(G.costs(weight), G.place(source), G.place(target))
    except InvalidValueError:
        raise _contradiction("Contradictory paths found: negative weights?") from None
    if found is None:
        raise nx.NetworkXNoPath(f"No path between {source} and {target}.")
    return found


# --- costs of any sign --------------------------------------------------------------------------------


def _unbounded() -> nx.NetworkXUnbounded:
    return nx.NetworkXUnbounded("Negative cycle detected.")


@offer(weight=attribute)
def bellman_ford_predecessor_and_distance(
    G: Graph, source: Any, target: Any = None, weight: Any = "weight", heuristic: Any = False
) -> tuple[dict[Any, list[Any]], dict[Any, Any]]:
    missing([source], G, "Node {} is not found in the graph")
    costs = G.costs(weight)
    if G.lists.has_negative_loop(costs):
        raise _unbounded()
    if len(G) == 1:
        return {source: []}, {source: 0}
    found, distances, cycle = G.lists.bellman_ford(costs, [G.place(source)], early=bool(heuristic))
    if cycle is not None:
        raise _unbounded()
    return found, distances


@offer(weight=attribute)
def single_source_bellman_ford(G: Graph, source: Any, target: Any = None, weight: Any = "weight") -> Any:
    if source == target:
        missing([source], G, "Node {} is not found in the graph")
        return 0, [source]
    costs = G.costs(weight)
    missing([source], G, "Source {} not in G")
    # A target that is no node is looked for as long as any other one.
    place = G.place(target) if target is not None and target in G else None
    found = G.lists.bellman_ford_paths(costs, G.place(source), place)
    if found is None:
        raise _unbounded()
    if target is None:
        return found
    distances, paths = found
    if place is None or target not in paths:
        raise nx.NetworkXNoPath(f"Target {target} cannot be reached from given sources")
    return distances[target], paths[target]


@offer(weight=attribute)
def single_source_bellman_ford_path(G: Graph, source: Any, weight: Any = "weight") -> dict[Any, Path]:
    paths: dict[Any, Path] = single_source_bellman_ford(G, source, weight=weight)[1]
    return paths


@offer(weight=attribute)
def single_source_bellman_ford_path_length(G: Graph, source: Any, weight: Any = "weight") -> dict[Any, Any]:
    return _relaxed(G, source, weight)


def _relaxed(G: Graph, source: Any, weight: Any, reverse: bool = False) -> dict[Any, Any]:
    costs = G.costs(weight)
    missing([source], G, "Source {} not in G")
    _, distances, cycle = G.lists.bellman_ford(costs, [G.place(source)], reverse=reverse)
    if cycle is not None:
        raise _unbounded()
    return distances


@offer(weight=attribute)
def bellman_ford_path(G: Graph, source: Any, target: Any, weight: Any = "weight") -> Path:
    path: Path = single_source_bellman_ford(G, source, target, weight)[1]
    return path


@offer(weight=attribute)
def bellman_ford_path_length(G: Graph, source: Any, target: Any, weight: Any = "weight") -> Any:
    if source == target:
        missing([source], G, "Node {} not found in graph")
        return 0
    distances = single_source_bellman_ford_path_length(G, source, weight)
    if target not in distances:
        raise nx.NetworkXNoPath(f"node {target} not reachable from {source}")
    return distances[target]


@offer(weight=attribute)
def all_pairs_bellman_ford_path_length(G: Graph, weight: Any = "weight") -> Iterator[Any]:
    G.costs(weight)

    def pairs() -> Iterator[Any]:
        for node in G:
            yield node, single_source_bellman_ford_path_length(G, node, weight)

    return pairs()


@offer(weight=attribute)
def all_pairs_bellman_ford_path(G: Graph, weight: Any = "weight") -> Iterator[Any]:
    G.costs(weight)

    def pairs() -> Iterator[Any]:
        for node in G:
            yield node, single_source_bellman_ford_path(G, node, weight)

    return pairs()


@offer(weight=attribute)
def negative_edge_cycle(G: Graph, weight: Any = "weight", heuristic: Any = True) -> bool:
    if G.lists.entry_count == 0:
        return False
    return G.lists.has_negative_cycle(G.costs(weight), early=bool(heuristic))


@offer(weight=attribute)
def find_negative_cycle(G: Graph, source: Any, weight: Any = "weight") -> Path:
    costs = G.costs(weight)
    missing([source], G, "Source {} not in G")
    before, _, v = G.lists.bellman_ford(costs, [G.place(source)])
    if v is None:
        raise nx.NetworkXError("No negative cycles detected.")
    # From here on step by step what NetworkX does with these predecessors.
    cycle: Path = []
    stack = [(v, list(before[v]))]
    seen = {v}
    while stack:
        node, preds = stack[-1]
        if v in preds:
            cycle.extend([node, v])
            cycle.reverse()
            return cycle
        if preds:
            neighbor = preds.pop()
            if neighbor not in seen:
                stack.append((neighbor, list(before[neighbor])))
                cycle.append(node)
                seen.add(neighbor)
        else:
            stack.pop()
            if cycle:
                cycle.pop()
            else:
                if G.lists.has_edge(G.place(v), G.place(v)):
                    raise NotImplementedError("NetworkX fails on this self-loop")
                raise nx.NetworkXError("Negative cycle is detected but not found")
    raise nx.NetworkXUnbounded("negative cycle detected but not identified")


@offer(weight=attribute)
def johnson(G: Graph, weight: Any = "weight") -> dict[Any, dict[Any, Path]]:
    costs = G.lists.reweighed(G.costs(weight))
    if costs is None:
        raise _unbounded()
    try:
        return {node: G.lists.distances_and_paths(costs, [place])[1] for place, node in enumerate(G)}
    except InvalidValueError:
        raise _contradiction() from None


def _infinite() -> float:
    return math.inf


def _distance_table() -> defaultdict[Any, Any]:
    return defaultdict(_infinite)


@offer(weight=attribute, since=(3, 7))
def floyd_warshall_predecessor_and_distance(
    G: Graph, weight: Any = "weight"
) -> tuple[dict[Any, dict[Any, Any]], dict[Any, dict[Any, Any]]]:
    found = G.lists.floyd_warshall(G.costs(weight), _distance_table)
    if found is None:
        raise _unbounded()
    return found


@offer(weight=attribute, since=(3, 7))
def floyd_warshall(G: Graph, weight: Any = "weight") -> dict[Any, dict[Any, Any]]:
    return floyd_warshall_predecessor_and_distance(G, weight)[1]


# --- A* -----------------------------------------------------------------------------------------------


@offer(weight=attribute)
def astar_path(
    G: Graph, source: Any, target: Any, heuristic: Any = None, weight: Any = "weight", *, cutoff: Any = None
) -> Path:
    missing([source], G, "Source {} is not in G")
    missing([target], G, "Target {} is not in G")
    costs = G.costs(weight)
    if costs.negative:
        raise NotImplementedError("the A* method takes no negative weights")
    estimate = None if heuristic is None else lambda node: heuristic(node, target)
    path = G.lists.astar(costs, G.place(source), G.place(target), estimate, cutoff or None)
    if path is None:
        raise nx.NetworkXNoPath(f"Node {target} not reachable from {source}")
    return path


@offer(weight=attribute)
def astar_path_length(
    G: Graph, source: Any, target: Any, heuristic: Any = None, weight: Any = "weight", *, cutoff: Any = None
) -> Any:
    if source not in G or target not in G:
        raise nx.NodeNotFound(f"Either source {source} or target {target} is not in G")
    path = astar_path(G, source, target, heuristic, weight, cutoff=cutoff)
    return sum(G.lists.costs_along(G.costs(weight), [G.place(node) for node in path]) or [])


# --- any method ---------------------------------------------------------------------------------------


def _method(weight: Any, method: Any) -> str:
    if method not in ("dijkstra", "bellman-ford"):
        raise ValueError(f"method not supported: {method}")
    return "unweighted" if weight is None else str(method)


@offer(weight=attribute)
def shortest_path(
    G: Graph, source: Any = None, target: Any = None, weight: Any = None, method: Any = "dijkstra"
) -> Any:
    method = _method(weight, method)
    if source is not None and target is not None:
        if method == "unweighted":
            return bidirectional_shortest_path(G, source, target)
        if method == "dijkstra":
            return bidirectional_dijkstra(G, source, target, weight)[1]
        return bellman_ford_path(G, source, target, weight)
    if source is not None:
        if method == "unweighted":
            return single_source_shortest_path(G, source)
        if method == "dijkstra":
            return single_source_dijkstra_path(G, source, weight=weight)
        return single_source_bellman_ford_path(G, source, weight=weight)
    if target is None:
        if method == "unweighted":
            return all_pairs_shortest_path(G)
        if method == "dijkstra":
            return all_pairs_dijkstra_path(G, weight=weight)
        return all_pairs_bellman_ford_path(G, weight=weight)
    if method == "unweighted":
        missing([target], G, "Source {} not in G")
        return G.lists.hop_paths(G.place(target), reverse=True)
    if method == "dijkstra":
        missing([target], G, "Node {} not found in graph")
        try:
            return G.lists.distances_and_paths(G.costs(weight), [G.place(target)], reverse=True)[1]
        except InvalidValueError:
            raise _contradiction() from None
    missing([target], G, "Source {} not in G")
    found = G.lists.bellman_ford_paths(G.costs(weight), G.place(target), reverse=True)
    if found is None:
        raise _unbounded()
    return {node: path[::-1] for node, path in found[1].items()}


@offer(weight=attribute)
def shortest_path_length(
    G: Graph, source: Any = None, target: Any = None, weight: Any = None, method: Any = "dijkstra"
) -> Any:
    method = _method(weight, method)
    if source is not None and target is not None:
        if method == "unweighted":
            return len(bidirectional_shortest_path(G, source, target)) - 1
        if method == "dijkstra":
            return dijkstra_path_length(G, source, target, weight)
        return bellman_ford_path_length(G, source, target, weight)
    if source is not None:
        if method == "unweighted":
            return single_source_shortest_path_length(G, source)
        if method == "dijkstra":
            return single_source_dijkstra_path_length(G, source, weight=weight)
        return single_source_bellman_ford_path_length(G, source, weight)
    if target is None:
        if method == "unweighted":
            return all_pairs_shortest_path_length(G)
        if method == "dijkstra":
            return all_pairs_dijkstra_path_length(G, weight=weight)
        return all_pairs_bellman_ford_path_length(G, weight)
    if method == "unweighted":
        missing([target], G, "Source {} is not in G")
        return G.lists.hops(G.place(target), reverse=True)
    if method == "dijkstra":
        missing([target], G, "Node {} not found in graph")
        return _distances(G, [G.place(target)], None, G.costs(weight), reverse=True)
    return _relaxed(G, target, weight, reverse=True)


@offer(weight=attribute)
def average_shortest_path_length(G: Graph, weight: Any = None, method: Any = None) -> float:
    if method is None:
        method = "unweighted" if weight is None else "dijkstra"
    if method not in ("unweighted", "dijkstra", "bellman-ford", "floyd-warshall", "floyd-warshall-numpy"):
        raise ValueError(f"method not supported: {method}")
    n = len(G)
    if n == 0:
        raise nx.NetworkXPointlessConcept("the null graph has no paths, thus there is no average shortest path length")
    if n == 1:
        return 0
    if G.is_directed() and len(G.lists.strong_components()) != 1:
        raise nx.NetworkXError("Graph is not strongly connected.")
    if not G.is_directed() and G.lists.component_count() != 1:
        raise nx.NetworkXError("Graph is not connected.")
    if method == "floyd-warshall-numpy":
        raise NotImplementedError("the method works with NumPy")
    if method == "floyd-warshall":
        if VERSION < (3, 7):
            raise NotImplementedError("the method is another one before NetworkX 3.7")
        tables = floyd_warshall(G, weight).values()
        return float(sum(sum(table.values()) for table in tables) / (n * (n - 1)))
    if method == "bellman-ford":
        total = sum(sum(own.values()) for _, own in all_pairs_bellman_ford_path_length(G, weight))
        return float(total / (n * (n - 1)))
    costs = None if method == "unweighted" else G.costs(weight)
    try:
        total = sum(reach[1] for reach in G.lists.reach(costs, list(range(n))))
    except InvalidValueError:
        raise _contradiction() from None
    return float(total / (n * (n - 1)))


# --- all of them --------------------------------------------------------------------------------------


def _refuse_repeats(G: Graph, weight: Any) -> None:
    if VERSION < (3, 7) and weight is not None and (G.costs(weight).zero or G.costs(weight).negative):
        raise NotImplementedError("NetworkX before 3.7 repeats paths beside edges whose weight is not greater than 0")


def _shortest(G: Graph, source: Any, weight: Any, method: Any) -> _Shortest:
    """What leads from ``source`` to every other node on a shortest path."""
    if weight is None:
        missing([source], G, "Source {} not in G")
        found = _Shortest.of(G.lists, None, G.place(source))
    elif method == "dijkstra":
        missing([source], G, "Node {} is not found in the graph")
        try:
            found = _Shortest.of(G.lists, G.costs(weight), G.place(source))
        except InvalidValueError:
            raise _contradiction() from None
    elif method == "bellman-ford":
        missing([source], G, "Node {} is not found in the graph")
        costs = G.costs(weight)
        loop = G.lists.has_negative_loop(costs)
        found = None if loop else _Shortest.of(G.lists, costs, G.place(source), bellman_ford=True)
    else:
        raise ValueError(f"method not supported: {method}")
    if found is None:
        raise _unbounded()
    return found


@offer(weight=attribute)
def all_shortest_paths(
    G: Graph, source: Any, target: Any, weight: Any = None, method: Any = "dijkstra"
) -> Iterator[Path]:
    _refuse_repeats(G, weight)
    search = _shortest(G, source, weight, method)

    def found() -> Iterator[Path]:
        place = G.find(target)
        paths = None if place is None else search.paths(place)
        if paths is None:
            raise nx.NetworkXNoPath(f"Target {target} cannot be reached from given sources")
        yield from paths

    return found()


@offer(weight=attribute)
def single_source_all_shortest_paths(
    G: Graph, source: Any, weight: Any = None, method: Any = "dijkstra"
) -> Iterator[tuple[Any, list[Path]]]:
    _refuse_repeats(G, weight)

    def found() -> Iterator[tuple[Any, list[Path]]]:
        search = _shortest(G, source, weight, method)
        places = search.places()
        for node, place in zip(G.lists.nodes(places), places, strict=True):
            yield node, list(search.paths(place) or ())

    return found()


@offer(weight=attribute)
def all_pairs_all_shortest_paths(
    G: Graph, weight: Any = None, method: Any = "dijkstra"
) -> Iterator[tuple[Any, dict[Any, list[Path]]]]:
    _refuse_repeats(G, weight)

    def found() -> Iterator[tuple[Any, dict[Any, list[Path]]]]:
        for node in G:
            yield node, dict(single_source_all_shortest_paths(G, node, weight, method))

    return found()


# --- simple paths -------------------------------------------------------------------------------------


@offer()
def is_simple_path(G: Graph, nodes: Any) -> bool:
    if len(nodes) == 0:
        return False
    if len(nodes) == 1:
        return nodes[0] in G
    if not all(node in G for node in nodes) or len(set(nodes)) != len(nodes):
        return False
    places = [G.place(node) for node in nodes]
    return all(G.lists.has_edge(u, v) for u, v in itertools.pairwise(places))


def _simple(G: Graph, source: Any, target: Any, cutoff: Any) -> _SimplePaths | None:
    if source not in G:
        raise nx.NodeNotFound(f"source node {source} not in graph")
    if target in G:
        targets = {target}
    else:
        try:
            targets = set(target)
        except TypeError as err:
            raise nx.NodeNotFound(f"target node {target} not in graph") from err
    if cutoff is None:
        cutoff = len(G) - 1
    if not cutoff >= 0 or not targets:
        return None
    # (No path ends at what is no node.)
    places = [place for node in targets if (place := G.find(node)) is not None]
    return _SimplePaths(G.lists, G.place(source), places, whole(cutoff))


@offer()
def all_simple_paths(G: Graph, source: Any, target: Any, cutoff: Any = None) -> Iterator[Path]:
    paths = _simple(G, source, target, cutoff)
    if paths is not None:
        for path, _ in paths:
            yield path


@offer()
def all_simple_edge_paths(G: Graph, source: Any, target: Any, cutoff: Any = None) -> Iterator[list[Any]]:
    keys = G.edge_keys() if G.is_multigraph() else None

    def found() -> Iterator[list[Any]]:
        for path, edges in _simple(G, source, target, cutoff) or ():
            pairs = itertools.pairwise(path)
            if keys is None:
                yield list(pairs)
            else:
                yield [(u, v, keys[place]) for (u, v), place in zip(pairs, edges, strict=True)]

    return found()


@offer(weight=attribute)
def shortest_simple_paths(G: Graph, source: Any, target: Any, weight: Any = None) -> Iterator[Path]:
    costs = None if weight is None else G.costs(weight)

    def found() -> Iterator[Path]:
        missing([source], G, "source node {} not in graph")
        missing([target], G, "target node {} not in graph")
        paths = _CheapestPaths(G.lists, costs, G.place(source), G.place(target))
        try:
            path = next(paths, None)
            if path is None:
                raise nx.NetworkXNoPath(f"No path between {source} and {target}.")
            yield path
            yield from paths
        except InvalidValueError:
            raise _contradiction("Contradictory paths found: negative weights?") from None

    return found()
