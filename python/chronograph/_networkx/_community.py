"""Communities, partitions, and how alike the ends of edges are."""

from __future__ import annotations

import math
from itertools import combinations
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._native import _greedy_modularity_communities
from chronograph._networkx._graph import MISSING, Graph
from chronograph._networkx._offer import VERSION, as_floats, finite, offer, or_none, text, whole_number


@offer(once="communities")
def is_partition(G: Graph, communities: Any) -> bool:
    if not isinstance(communities, list):
        communities = list(communities)
    nodes = {node for community in communities for node in community if node in G}
    return len(G) == len(nodes) == sum(len(community) for community in communities)


@offer(once="communities", since=(3, 7))
def is_cover(G: Graph, communities: Any) -> bool:
    if not isinstance(communities, list):
        communities = list(communities)
    return len({node for community in communities for node in community if node in G}) == len(G)


@offer(once="communities")
def modularity(G: Graph, communities: Any, weight: Any = "weight", resolution: Any = 1) -> Any:
    from networkx.algorithms.community.quality import NotAPartition

    costs = as_floats(G.weights(weight))
    if not isinstance(communities, list):
        communities = list(communities)
    if not is_partition(G, communities):
        raise NotAPartition(G.title(), communities)
    directed = G.is_directed()
    out = G.lists.degrees(costs, "out" if directed else "both")
    inc = G.lists.degrees(costs, "in") if directed else out
    total = sum(out)
    m = total if directed else total / 2
    if m == 0:
        if VERSION >= (3, 7):
            return 0
        raise ZeroDivisionError("division by zero")
    # The number of the community of each node, which is in one.
    own = [0] * len(G)
    for number, community in enumerate(communities):
        for node in community:
            own[G.place(node)] = number
    inner = G.lists.inner_costs(costs, own, len(communities))
    out_sums: list[Any] = [0] * len(communities)
    in_sums: list[Any] = [0] * len(communities)
    for place, number in enumerate(own):
        out_sums[number] += out[place]
        in_sums[number] += inc[place]
    norm = 1 / total**2
    parts = zip(inner, out_sums, in_sums, strict=True)
    return sum(edges / m - resolution * a * b * norm for edges, a, b in parts)


@offer()
def partition_quality(G: Graph, partition: Any) -> tuple[float, float]:
    community = {}
    for number, part in enumerate(partition):
        for node in part:
            community[node] = number
    possible = 0
    if not G.is_multigraph():
        possible = sum(len(a) * len(b) for a, b in combinations(partition, 2))
        if G.is_directed():
            possible *= 2
    n = len(G)
    pairs = n * (n - 1) if G.is_directed() else n * (n - 1) // 2
    own = [community[node] for node in G]
    inner = count = 0
    for u, v, _, parallel in G.lists.edges():
        count += parallel
        if own[u] == own[v]:
            inner += parallel
    coverage = inner / count
    if G.is_multigraph():
        return coverage, -1.0
    return coverage, (inner + possible - (count - inner)) / pairs


def _ranked(G: Graph) -> list[int]:
    """The places of the nodes in the order in which Python has the nodes."""

    def plain(node: Any) -> bool:
        return type(node) in (int, str) or (type(node) is float and node == node)

    kinds = {type(node) for node in G}
    if kinds == {tuple}:
        fine = all(plain(item) for node in G for item in node)
    else:
        fine = all(plain(node) for node in G) and (kinds <= {int, float} or len(kinds) == 1)
    if fine:
        try:
            nodes = G.nodes
            return sorted(range(len(G)), key=nodes.__getitem__)
        except TypeError:
            pass
    raise NotImplementedError("NetworkX compares the nodes, which have no order")


@offer(cutoff=whole_number, best_n=or_none(whole_number), resolution=finite)
def greedy_modularity_communities(
    G: Graph, weight: Any = None, resolution: Any = 1, cutoff: Any = 1, best_n: Any = None
) -> list[Any]:
    n = len(G)
    if G.lists.entry_count == 0:
        return [{node} for node in G]
    if cutoff < 1 or cutoff > n:
        raise ValueError(f"cutoff must be between 1 and {n}. Got {cutoff}.")
    if best_n is not None:
        if best_n < 1 or best_n > n:
            raise ValueError(f"best_n must be between 1 and {n}. Got {best_n}.")
        if best_n < cutoff:
            raise ValueError(f"Must have best_n >= cutoff. Got {best_n} < {cutoff}")
        if best_n == 1:
            return [set(G)]
    if G.is_directed():
        raise NotImplementedError("the library has the method for undirected graphs")
    costs = as_floats(G.weights(weight))
    if costs is not None and not any(G.lists.degrees(costs)):
        raise NotImplementedError("NetworkX divides by the sum of the weights, which is 0")
    # Of several equal gains NetworkX takes that of the least nodes, so the version has them in their order.
    order = _ranked(G)
    version = G.lists.version(costs, total=True, order=order)
    merged = _greedy_modularity_communities(version, float(resolution), cutoff, best_n, weighted=True)
    # A community is where the node was that the others have joined.
    places = {order[rank]: [order[own] for own in members] for rank, members in enumerate(merged) if members}
    communities = [frozenset(G.nodes[place] for place in places[place]) for place in sorted(places)]
    communities.sort(key=len, reverse=True)
    while best_n is not None and len(communities) > best_n:
        first, second, *rest = communities
        communities = sorted([first | second, *rest], key=len, reverse=True)
    return communities


# --- assortativity ------------------------------------------------------------------------------------


def _direction(value: Any, allowed: tuple[str, ...], message: str) -> str:
    if value not in allowed:
        raise nx.NetworkXError(message)
    return "both" if value == "in+out" else str(value)


@offer(source=text, target=text, few="nodes")
def average_neighbor_degree(
    G: Graph, source: Any = "out", target: Any = "out", nodes: Any = None, weight: Any = None
) -> dict[Any, float]:
    kinds = ("in", "out", "in+out")
    if G.is_directed():
        own = _direction(source, kinds, f"source argument {source} must be 'in', 'out' or 'in+out'")
        other = _direction(target, kinds, f"target argument {target} must be 'in', 'out' or 'in+out'")
    else:
        if source != "out" or target != "out":
            raise nx.NetworkXError("source and target arguments are only supported for directed graphs")
        own = other = "both"
    if G.is_multigraph() and weight is not None:
        raise NotImplementedError("NetworkX has no weights of parallel edges here")
    costs = G.weights(weight)
    degrees = G.lists.degrees(costs, own)
    if nodes in G:
        # NetworkX has one degree for one node, and goes through it.
        iter(degrees[G.place(nodes)])
    sums = G.lists.neighbor_degrees(costs, own, other)
    out = {}
    for place in G.bunch(nodes):
        degree = degrees[place]
        out[G.nodes[place]] = 0.0 if degree == 0 else sums[place] / degree
    return out


@offer(source=text, target=text, few="nodes")
def average_degree_connectivity(
    G: Graph, source: Any = "in+out", target: Any = "in+out", nodes: Any = None, weight: Any = None
) -> dict[Any, Any]:
    kinds = ("in", "out", "in+out")
    if G.is_directed():
        own = _direction(source, kinds, 'source must be one of "in", "out", or "in+out"')
        other = _direction(target, kinds, 'target must be one of "in", "out", or "in+out"')
        # (For both directions, the neighbors are those that a node leads to.)
        side = "in" if source == "in" else "out"
    else:
        if source != "in+out" or target != "in+out":
            raise nx.NetworkXError("source and target arguments are only supported for directed graphs")
        own = other = side = "both"
    if G.is_multigraph() and weight is not None:
        raise NotImplementedError("NetworkX has no weights of parallel edges here")
    costs = G.weights(weight)
    degrees = G.lists.degrees(None, own)
    strengths = degrees if costs is None else G.lists.degrees(costs, own)
    sums = G.lists.neighbor_degrees(costs, side, other)
    totals: dict[Any, Any] = {}
    norms: dict[Any, Any] = {}
    for place in G.bunch(nodes):
        degree = degrees[place]
        norms[degree] = norms.get(degree, 0) + strengths[place]
        totals[degree] = totals.get(degree, 0) + sums[place]
    return {degree: total if norms[degree] == 0 else total / norms[degree] for degree, total in totals.items()}


@offer()
def degree_assortativity_coefficient(
    G: Graph, x: Any = "out", y: Any = "in", weight: Any = None, nodes: Any = None
) -> float:
    if nodes is not None:
        raise NotImplementedError("NetworkX looks at a part of the graph")
    if G.is_multigraph() or (G.is_directed() and (x not in ("in", "out") or y not in ("in", "out"))):
        raise NotImplementedError("the library has the degrees of simple graphs")
    costs = as_floats(G.weights(weight))
    if G.lists.entry_count == 0:
        raise NotImplementedError("NetworkX divides 0 by 0")
    library = G.library(costs)
    first, second = (G.lists.degrees(costs, kind if G.is_directed() else "both") for kind in (x, y))
    _check_squares(first + second)
    if len(_pairs(G, first, second)) == 1:
        return math.nan
    return _defined(alg.degree_assortativity_coefficient(library.snapshot, x=x, y=y, weighted=library.weighted))


def _check_squares(values: list[Any]) -> None:
    """Refuses numbers whose squares, and the products of these, NumPy does not hold. NetworkX goes on with what is
    left of them."""
    most = 3_037_000_499 if all(type(value) is int for value in values) else 1e75
    if any(abs(value) > most for value in values):
        raise NotImplementedError("NumPy has no room for the squares of such large numbers")


def _pairs(G: Graph, first: list[Any], second: list[Any]) -> set[tuple[Any, Any]]:
    """The values at the two ends of the edges. If they are the same for all, NetworkX divides 0 by 0."""
    pairs = {(first[u], second[v]) for u, v, _, _ in G.lists.edges()}
    return pairs if G.is_directed() else pairs | {(b, a) for a, b in pairs}


def _defined(value: float) -> float:
    if not math.isfinite(value):
        raise NotImplementedError("NetworkX divides by 0, or by what rounding has made of it")
    return value


def _node_values(G: Graph, name: Any) -> list[Any]:
    values = G.values(name)
    if any(value is MISSING for value in values):
        raise NotImplementedError("a node does not have the attribute")
    return values


@offer()
def numeric_assortativity_coefficient(G: Graph, attribute: Any, nodes: Any = None) -> float:
    if nodes is not None or G.is_multigraph() or G.lists.entry_count == 0:
        raise NotImplementedError("the library has the values of all nodes of a simple graph with edges")
    values = _node_values(G, attribute)
    if not all(type(value) in (int, float) for value in values):
        raise NotImplementedError("the values must be of type int or float")
    _check_squares(values)
    if len(_pairs(G, values, values)) == 1:
        return math.nan
    library = G.library()
    given = {library.id(G, node): value for node, value in zip(G, values, strict=True)}
    return _defined(alg.numeric_assortativity_coefficient(library.snapshot, given))


@offer()
def attribute_assortativity_coefficient(G: Graph, attribute: Any, nodes: Any = None) -> float:
    if nodes is not None or G.is_multigraph() or G.lists.entry_count == 0:
        raise NotImplementedError("the library has the values of all nodes of a simple graph with edges")
    values = _node_values(G, attribute)
    pairs = _pairs(G, values, values)
    if len(pairs) == 1 and all(a == b for a, b in pairs):
        return math.nan
    library = G.library()
    given = {library.id(G, node): value for node, value in zip(G, values, strict=True)}
    return _defined(alg.attribute_assortativity_coefficient(library.snapshot, given))
