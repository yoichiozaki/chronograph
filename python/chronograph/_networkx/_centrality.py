"""Centralities."""

from __future__ import annotations

import math
from collections import defaultdict
from collections.abc import Callable, Iterable, Mapping
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._errors import InvalidValueError
from chronograph._networkx._graph import Graph, Library, Version
from chronograph._networkx._offer import attribute, missing, no_weight_of_0, offer, undirected_simple

# --- degrees ------------------------------------------------------------------------------------------


def _shares(G: Graph, direction: str) -> dict[Any, Any]:
    if len(G) <= 1:
        return {node: 1 for node in G}
    scale = 1.0 / (len(G) - 1.0)
    return {node: degree * scale for node, degree in zip(G, G.lists.degrees(None, direction), strict=True)}


@offer()
def degree_centrality(G: Graph) -> dict[Any, Any]:
    return _shares(G, "both")


@offer()
def in_degree_centrality(G: Graph) -> dict[Any, Any]:
    return _shares(G, "in")


@offer()
def out_degree_centrality(G: Graph) -> dict[Any, Any]:
    return _shares(G, "out")


# --- distances ----------------------------------------------------------------------------------------


@offer(distance=attribute)
def closeness_centrality(
    G: Graph, u: Any = None, distance: Any = None, wf_improved: Any = True, *, sp: Any = None
) -> Any:
    n = len(G)

    def closeness(reached: int, total: Any) -> float:
        if not total > 0.0 or n <= 1:
            return 0.0
        value = (reached - 1.0) / total
        if wf_improved:
            value *= (reached - 1.0) / (n - 1)
        return float(value)

    if sp is not None:
        if G.is_directed():
            turned: dict[Any, dict[Any, Any]] = defaultdict(dict)
            for source, distances in sp.items():
                for target, length in distances.items():
                    turned[target][source] = length
            sp = turned
        values = {node: closeness(len(sp[node]), sum(sp[node].values())) for node in (G if u is None else [u])}
        return values if u is None else values[u]
    costs = None if distance is None else G.costs(distance)
    if u is not None:
        missing([u], G, "Source {} is not in G" if distance is None else "Node {} not found in graph")
    places = list(range(n)) if u is None else [G.place(u)]
    try:
        found = G.lists.reach(costs, places, reverse=True)
    except InvalidValueError:
        raise ValueError("Contradictory paths found:", "negative weights?") from None
    result = [closeness(reached, total) for reached, total, _, _ in found]
    return dict(zip(G, result, strict=True)) if u is None else result[0]


@offer(distance=attribute)
def harmonic_centrality(G: Graph, nbunch: Any = None, distance: Any = None, sources: Any = None) -> dict[Any, Any]:
    nodes = G.nodes
    # The order of sets, as in NetworkX.
    wanted = set(nodes if nbunch is None else [nodes[place] for place in G.bunch(nbunch)])
    costs = None if distance is None else G.costs(distance)
    if costs is not None and costs.negative:
        raise NotImplementedError("the distances cannot be negative")
    if sources is None:
        places = [G.place(node) for node in wanted]
        found = G.lists.reach(costs, places, reverse=True)
        # (NetworkX begins with the integer 0.)
        return {node: inverse or 0 for node, (_, _, inverse, _) in zip(wanted, found, strict=True)}
    centrality: dict[Any, Any] = dict.fromkeys(wanted, 0)
    for place in dict.fromkeys(G.bunch(sources)):
        lengths = G.lists.hops(place) if costs is None else G.lists.distances(costs, [place])
        for node, length in lengths.items():
            if length != 0 and node in centrality:
                centrality[node] += 1 / length
    return centrality


# --- betweenness --------------------------------------------------------------------------------------


def _rescaled(
    values: dict[Any, float], n: int, normalized: Any, directed: bool, endpoints: Any = True, sampled: Any = None
) -> dict[Any, float]:
    """The scales of NetworkX: for a sample of sources they estimate the values for all of them."""
    k = None if sampled is None else len(sampled)
    N = n if endpoints else n - 1
    if N < 2:
        return values
    sources = N if k is None else k
    correction = 1 if directed else 2
    if k is None or endpoints:
        scale = 1 / (sources * (N - 1)) if normalized else N / (sources * correction)
        return {key: value * scale for key, value in values.items()} if scale != 1 else values
    if normalized:
        own = 1 / ((sources - 1) * (N - 1)) if sources > 1 else math.nan
        other = 1 / (sources * (N - 1))
    else:
        own = N / ((sources - 1) * correction) if sources > 1 else math.nan
        other = N / (sources * correction)
    among = set(sampled)
    return {key: value * (own if key in among else other) for key, value in values.items()}


def _sources(G: Graph, k: Any, seed: Any) -> tuple[list[int], Any]:
    if k is None:
        return list(range(len(G))), None
    sampled = seed.sample(G.nodes, k)
    return [G.place(node) for node in sampled], sampled


@offer(weight=attribute)
def betweenness_centrality(
    G: Graph, k: Any = None, normalized: Any = True, weight: Any = None, endpoints: Any = False, seed: Any = None
) -> dict[Any, float]:
    costs = None if weight is None else G.costs(weight)
    _no_negative(costs)
    places, sampled = _sources(G, None if k == len(G) else k, seed)
    values = G.lists.betweenness(costs, places, endpoints=bool(endpoints))
    result = dict(zip(G, values, strict=True))
    return _rescaled(result, len(G), normalized, G.is_directed(), endpoints, sampled)


def _no_negative(costs: Any) -> None:
    if costs is not None and costs.negative:
        raise NotImplementedError("shortest paths with negative weights are not counted")


def _by_edge(G: Graph, values: list[float], scaled: Callable[[dict[Any, float]], Any], costs: Any) -> Any:
    """The values of the edges by their ends and, in a multigraph, the keys of the cheapest parallel ones."""
    nodes, edges = G.nodes, G.lists.edges()
    result = scaled({(nodes[u], nodes[v]): value for (u, v, _, _), value in zip(edges, values, strict=True)})
    if not G.is_multigraph():
        return result
    keys = G.edge_keys()
    lengths = None if costs is None else G.lists.costs_of(costs)
    out = {}
    for u, v, first, count in edges:
        places = range(first, first + count)
        least = None if lengths is None else min(lengths[place] for place in places)
        cheapest = [place for place in places if lengths is None or lengths[place] == least]
        value = result[nodes[u], nodes[v]] / len(cheapest)
        for place in places:
            out[nodes[u], nodes[v], keys[place]] = value if place in cheapest else 0.0
    return out


@offer(weight=attribute)
def edge_betweenness_centrality(
    G: Graph, k: Any = None, normalized: Any = True, weight: Any = None, seed: Any = None
) -> dict[Any, float]:
    costs = None if weight is None else G.costs(weight)
    _no_negative(costs)
    places, sampled = _sources(G, k, seed)
    values = G.lists.betweenness(costs, places, edges=True)

    def scaled(result: dict[Any, float]) -> dict[Any, float]:
        return _rescaled(result, len(G), normalized, G.is_directed(), sampled=sampled)

    result: dict[Any, float] = _by_edge(G, values, scaled, costs)
    return result


def _again(value: Any) -> str:
    """For an iterable that NetworkX goes through more than once."""
    return "an iterator can be read only once" if value is not None and iter(value) is value else ""


def _subset(G: Graph, sources: Iterable[Any], targets: Iterable[Any]) -> tuple[list[int], list[int]]:
    places = [place for node in set(targets) if (place := G.find(node)) is not None]
    return [G.place(node) for node in sources], places


@offer(weight=attribute, sources=_again, targets=_again)
def betweenness_centrality_subset(
    G: Graph, sources: Any, targets: Any, normalized: Any = False, weight: Any = None
) -> dict[Any, float]:
    costs = None if weight is None else G.costs(weight)
    _no_negative(costs)
    values = G.lists.betweenness(costs, *_subset(G, sources, targets))
    result = dict(zip(G, values, strict=True))
    return _rescaled(result, len(G), normalized, G.is_directed(), endpoints=False)


@offer(weight=attribute, sources=_again, targets=_again)
def edge_betweenness_centrality_subset(
    G: Graph, sources: Any, targets: Any, normalized: Any = False, weight: Any = None
) -> dict[Any, float]:
    costs = None if weight is None else G.costs(weight)
    _no_negative(costs)
    if costs is not None and costs.zero and G.loop_count():
        raise NotImplementedError("for NetworkX, a self-loop of cost 0 can be a part of shortest paths")
    values = G.lists.betweenness(costs, *_subset(G, sources, targets), edges=True)

    def scaled(result: dict[Any, float]) -> dict[Any, float]:
        return _rescaled(result, len(G), normalized, G.is_directed())

    result: dict[Any, float] = _by_edge(G, values, scaled, costs)
    return result


# --- the two sides of a bipartite graph ---------------------------------------------------------------


def _two_groups(G: Graph, nodes: Any) -> tuple[set[Any], set[Any]]:
    top = set(nodes)
    return top, set(G) - top


@offer("bipartite_degree_centrality")
def bipartite_degree_centrality(G: Graph, nodes: Any) -> dict[Any, float]:
    top, bottom = _two_groups(G, nodes)
    degrees = G.lists.degrees()
    centrality = {}
    for own, other in ((top, bottom), (bottom, top)):
        scale = 1.0 / len(other)
        if own in G:
            raise NotImplementedError("the nodes are a node themselves")
        for place in G.bunch(own):
            centrality[G.nodes[place]] = degrees[place] * scale
    return centrality


@offer("bipartite_betweenness_centrality")
def bipartite_betweenness_centrality(G: Graph, nodes: Any) -> dict[Any, float]:
    top, bottom = _two_groups(G, nodes)
    n, m = len(top), len(bottom)

    def most(n: int, m: int) -> float:
        s, t = divmod(n - 1, m)
        return ((m**2) * ((s + 1) ** 2) + m * (s + 1) * (2 * t - s - 1) - t * ((2 * s) - t + 3)) / 2.0

    scales = (most(n, m), most(m, n))
    betweenness = betweenness_centrality(G, normalized=False)
    for own, scale in zip((top, bottom), scales, strict=True):
        for node in own:
            betweenness[node] /= scale
    return betweenness


@offer("bipartite_closeness_centrality")
def bipartite_closeness_centrality(G: Graph, nodes: Any, normalized: Any = True) -> dict[Any, float]:
    top, bottom = _two_groups(G, nodes)
    closeness = {}
    for own, other in ((top, bottom), (bottom, top)):
        missing(own, G, "Source {} is not in G")
        found = G.lists.reach(None, [G.place(node) for node in own])
        for node, (reached, total, _, _) in zip(own, found, strict=True):
            closeness[node] = 0.0
            if total > 0:
                closeness[node] = (len(other) + 2 * (len(own) - 1)) / total
                if normalized:
                    closeness[node] *= (reached - 1) / (len(G) - 1)
    return closeness


# --- power iterations ---------------------------------------------------------------------------------


def _count(value: Any) -> int:
    """How many rounds ``range(value)`` has."""
    return len(range(value))


def _all_nodes(G: Graph, values: Mapping[Any, Any], name: str) -> list[float]:
    """The values of a dict by place, if it has one for every node and no other."""
    if len(values) != len(G) or not all(node in G for node in values):
        raise NotImplementedError(f"{name} must have a value for every node of the graph and no other")
    return [float(values[node]) for node in G]


@offer(weight=attribute)
def pagerank(
    G: Graph,
    alpha: Any = 0.85,
    personalization: Any = None,
    max_iter: Any = 100,
    tol: Any = 1e-06,
    nstart: Any = None,
    weight: Any = "weight",
    dangling: Any = None,
) -> dict[Any, float]:
    n = len(G)
    if n == 0:
        return {}
    costs = None if weight is None else G.costs(weight)
    even = [1.0 / n] * n

    def shares(values: Any, error: Exception) -> list[float]:
        given = [float(values.get(node, 0)) for node in G]
        total = math.fsum(given)
        if total == 0:
            raise error
        return [value / total for value in given]

    jump = even if personalization is None else shares(personalization, ZeroDivisionError())
    # (0 divided by 0 is no number for NumPy, and never settles.)
    never = nx.PowerIterationFailedConvergence(max_iter)
    start = even if nstart is None else shares(nstart, never)
    stuck = jump if dangling is None else shares(dangling, never)
    ranks = G.lists.pagerank(costs, float(alpha), start, jump, stuck, _count(max_iter), n * tol)
    if ranks is None:
        raise nx.PowerIterationFailedConvergence(max_iter)
    return dict(zip(G, ranks, strict=True))


@offer(weight=attribute)
def eigenvector_centrality(
    G: Graph, max_iter: Any = 100, tol: Any = 1e-06, nstart: Any = None, weight: Any = None
) -> dict[Any, float]:
    n = len(G)
    if n == 0:
        raise nx.NetworkXPointlessConcept("cannot compute centrality for the null graph")
    start = [1.0] * n if nstart is None else _all_nodes(G, nstart, "nstart")
    if not any(start):
        raise nx.NetworkXError("initial vector cannot have all zero values")
    total = sum(start)
    costs = G.costs(weight) if weight else None
    values = G.lists.eigenvector_centrality(costs, [value / total for value in start], _count(max_iter), n * tol)
    if values is None:
        raise nx.PowerIterationFailedConvergence(max_iter)
    result = dict(zip(G, values, strict=True))
    return result if nstart is None else {node: result[node] for node in nstart}


@offer(weight=attribute)
def katz_centrality(
    G: Graph,
    alpha: Any = 0.1,
    beta: Any = 1.0,
    max_iter: Any = 1000,
    tol: Any = 1e-06,
    nstart: Any = None,
    normalized: Any = True,
    weight: Any = None,
) -> dict[Any, float]:
    n = len(G)
    if n == 0:
        return {}
    start = [0.0] * n if nstart is None else _all_nodes(G, nstart, "nstart")
    try:
        base = [float(beta)] * n
    except (TypeError, ValueError, AttributeError) as err:
        if set(beta) != set(G):
            raise nx.NetworkXError("beta dictionary must have a value for every node") from err
        base = [float(beta[node]) for node in G]
    costs = None if weight is None else G.costs(weight)
    values = G.lists.katz_centrality(costs, float(alpha), base, start, _count(max_iter), n * tol)
    if values is None:
        raise nx.PowerIterationFailedConvergence(max_iter)
    length = math.hypot(*values) if normalized else 1.0
    scale = 1.0 / length if length else 1.0
    result = {node: value * scale for node, value in zip(G, values, strict=True)}
    return result if nstart is None else {node: result[node] for node in nstart}


def _power_iteration(method: Any) -> str:
    return "the method works with SciPy" if method == "svd" else ""


@offer(method=_power_iteration, since=(3, 7))
def hits(
    G: Graph,
    max_iter: Any = 100,
    tol: Any = 1e-08,
    nstart: Any = None,
    normalized: Any = True,
    *,
    method: Any = "power_iteration",
) -> tuple[dict[Any, float], dict[Any, float]]:
    if method != "power_iteration":
        raise ValueError(f"method not supported: {method}")
    n = len(G)
    if n == 0:
        return {}, {}
    start = [1.0 / n] * n
    if nstart is not None:
        absent = {node for node in G if node not in nstart}
        if absent:
            raise nx.NetworkXError(f"nstart must have a value for every node; missing: {absent}")
        given = [float(nstart[node]) for node in G]
        total = sum(given)
        if total == 0:
            raise nx.NetworkXError("nstart values must not sum to zero")
        start = [value / total for value in given]
    costs = G.costs("weight")
    if max_iter <= 0:
        raise nx.PowerIterationFailedConvergence(max_iter)
    found = G.lists.hubs_and_authorities(costs, start, _count(max_iter), tol)
    if found is None:
        raise nx.PowerIterationFailedConvergence(max_iter)
    hubs, authorities = found
    hub = sum(hubs) if normalized else 1.0
    authority = sum(authorities) if normalized else max(authorities)
    if hub == 0 or authority == 0:
        raise NotImplementedError("NetworkX divides by 0")
    return (
        dict(zip(G, (value / hub for value in hubs), strict=True)),
        dict(zip(G, (value / authority for value in authorities), strict=True)),
    )


# --- others -------------------------------------------------------------------------------------------


@offer()
def voterank(G: Graph, number_of_nodes: Any = None) -> list[Any]:
    if len(G) == 0:
        return []
    if number_of_nodes is None or number_of_nodes > len(G):
        number_of_nodes = len(G)
    return G.lists.voterank(len(range(number_of_nodes)))


def _undirected_walks(walk_type: Any) -> str:
    return "" if walk_type is None else "walk_type is for directed graphs"


@offer(weight=attribute, walk_type=_undirected_walks)
def laplacian_centrality(
    G: Graph,
    normalized: Any = True,
    nodelist: Any = None,
    weight: Any = "weight",
    walk_type: Any = None,
    alpha: Any = 0.95,
) -> dict[Any, Any]:
    if G.is_directed():
        raise NotImplementedError("the Laplacian of a directed graph is another one")
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("null graph has no centrality defined")
    costs = None if weight is None else G.costs(weight)
    if sum(G.lists.degrees(costs)) == 0:
        if normalized:
            raise ZeroDivisionError("graph with no edges has zero full energy")
        return {node: 0 for node in G}
    if nodelist is None:
        wanted = G.nodes
    else:
        wanted = list(nodelist)
        if len({G.nodes[place] for place in G.bunch(nodelist)}) != len(wanted):
            raise nx.NetworkXError("nodelist has duplicate nodes or nodes not in G")
    if costs is not None and not costs.exact:
        raise NotImplementedError("the function calculates with floats, which do not hold every weight beyond 2**53")
    library = G.library(weight, total=True)
    try:
        found = alg.laplacian_centrality(library.snapshot, normalized=bool(normalized), weighted=library.weighted)
    except InvalidValueError:
        raise NotImplementedError("NetworkX divides by 0") from None
    values = library.dict(found)
    return {node: values[node] for node in wanted}


def _edges(G: Graph) -> Library:
    """The graph without its weights. NetworkX leaves out the edges whose weight is 0."""
    if isinstance(G, Version) and G.costs("weight").zero:
        raise NotImplementedError("an edge with the weight 0 is none for NetworkX")
    return G.library()


@offer(graph=no_weight_of_0, normalized=lambda value: "the greatest eigenvalue scales the result" if value else "")
def subgraph_centrality(G: Graph, *, normalized: Any = False) -> dict[Any, float]:
    library = _edges(G)
    return library.dict(alg.subgraph_centrality(library.snapshot))


@offer(graph=no_weight_of_0)
def estrada_index(G: Graph) -> Any:
    undirected_simple(G)
    return sum(subgraph_centrality(G).values())


@offer(graph=no_weight_of_0)
def communicability(G: Graph) -> dict[Any, dict[Any, float]]:
    library = _edges(G)
    values = alg.communicability(library.snapshot)
    return {node: library.dict(own) for node, own in zip(G, values.values(), strict=True)}


@offer(graph=no_weight_of_0)
def communicability_betweenness_centrality(G: Graph) -> dict[Any, float]:
    if len(G) and G.lists.component_count() != 1:
        raise NotImplementedError("NetworkX divides 0 by 0 for nodes of different components")
    library = _edges(G)
    return library.dict(alg.communicability_betweenness_centrality(library.snapshot))
