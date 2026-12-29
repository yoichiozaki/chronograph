"""Flows, cuts and how many edges or nodes connect two others."""

from __future__ import annotations

import itertools
import math
from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._errors import InvalidValueError
from chronograph._networkx._graph import MISSING, Graph, Library
from chronograph._networkx._offer import absent, default_flow, offer

# --- flows --------------------------------------------------------------------------------------------


def _capacities(G: Graph, s: Any, t: Any, capacity: Any, more: dict[str, Any]) -> Library:
    if more:
        raise nx.NetworkXError("You have to explicitly set a flow_func if you need to pass parameters via kwargs.")
    for node in (s, t):
        if node not in G:
            raise nx.NetworkXError(f"node {node!s} not in graph")
    if s == t:
        raise nx.NetworkXError("source and sink are the same node")
    if G.is_multigraph():
        raise nx.NetworkXError("MultiGraph and MultiDiGraph not supported (yet).")
    return G.library(capacity, math.inf)


def _capacity(value: Any) -> str:
    return "a function for the capacities can only be asked in Python" if callable(value) else ""


@offer(flow_func=default_flow, capacity=_capacity)
def maximum_flow_value(
    flowG: Graph, _s: Any, _t: Any, capacity: Any = "capacity", flow_func: Any = None, **kwargs: Any
) -> int:
    library = _capacities(flowG, _s, _t, capacity, kwargs)
    return alg.maximum_flow_value(library.snapshot, library.id(flowG, _s), library.id(flowG, _t))


@offer(flow_func=default_flow, capacity=_capacity)
def minimum_cut(
    flowG: Graph, _s: Any, _t: Any, capacity: Any = "capacity", flow_func: Any = None, **kwargs: Any
) -> tuple[int, tuple[set[Any], set[Any]]]:
    library = _capacities(flowG, _s, _t, capacity, kwargs)
    source, sink = library.id(flowG, _s), library.id(flowG, _t)
    # Of several cuts NetworkX has the one with the fewest nodes on the side of the sink. That is the side of the
    # source in the graph with all edges turned around, which the library makes as small as it can.
    turned = alg.reverse(library.snapshot) if flowG.is_directed() else library.snapshot
    value, (behind, _) = alg.minimum_cut(turned, sink, source)
    unreachable = set(library.nodes(behind))
    return value, (set(flowG) - unreachable, unreachable)


@offer(flow_func=default_flow, capacity=_capacity)
def minimum_cut_value(
    flowG: Graph, _s: Any, _t: Any, capacity: Any = "capacity", flow_func: Any = None, **kwargs: Any
) -> int:
    return maximum_flow_value(flowG, _s, _t, capacity, flow_func, **kwargs)


# --- connectivity -------------------------------------------------------------------------------------


def _ends(G: Graph, s: Any, t: Any) -> bool:
    """Whether there are two nodes, or none."""
    if (s is None) != (t is None):
        raise nx.NetworkXError("Both source and target must be specified.")
    for node in (s, t):
        if node is not None and node not in G:
            raise nx.NetworkXError(f"node {node} not in graph")
    return s is not None


_all = absent("the search does not stop at a cutoff")


@offer(flow_func=default_flow, cutoff=_all)
def edge_connectivity(G: Graph, s: Any = None, t: Any = None, flow_func: Any = None, cutoff: Any = None) -> int:
    library = G.library()
    if _ends(G, s, t):
        if s == t:
            raise nx.NetworkXError("source and sink are the same node")
        return alg.edge_connectivity(library.snapshot, library.id(G, s), library.id(G, t))
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Connectivity is undefined for the null graph.")
    if len(G) == 1:
        raise NotImplementedError("NetworkX has the degree of a single node")
    if not G.is_directed() and (G.loop_count() or G.lists.slot_count > G.lists.entry_count):
        raise NotImplementedError("for NetworkX, parallel edges and self-loops count for degrees, but not for flows")
    return alg.edge_connectivity(library.snapshot)


@offer(flow_func=default_flow, since=(3, 7))
def node_connectivity(G: Graph, s: Any = None, t: Any = None, flow_func: Any = None) -> int:
    library = G.library()
    if _ends(G, s, t):
        if s == t:
            raise NotImplementedError("NetworkX has a flow from a node to itself")
        return alg.node_connectivity(library.snapshot, library.id(G, s), library.id(G, t))
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Connectivity is undefined for the null graph.")
    return alg.node_connectivity(library.snapshot)


_fresh = absent("the network cannot be used again")


def _pairs(G: Graph, nodes: Any) -> Iterator[tuple[Any, Any]]:
    """The pairs of nodes whose connectivity NetworkX looks for."""
    return itertools.permutations(nodes, 2) if G.is_directed() else itertools.combinations(nodes, 2)


@offer(flow_func=default_flow, auxiliary=_fresh, residual=_fresh, cutoff=_all)
def local_edge_connectivity(
    G: Graph, s: Any, t: Any, flow_func: Any = None, auxiliary: Any = None, residual: Any = None, cutoff: Any = None
) -> int:
    for node in (s, t):
        if node not in G:
            raise nx.NetworkXError(f"node {node!s} not in graph")
    if s == t:
        raise nx.NetworkXError("source and sink are the same node")
    library = G.library()
    return alg.edge_connectivity(library.snapshot, library.id(G, s), library.id(G, t))


@offer(flow_func=default_flow, auxiliary=_fresh, residual=_fresh, cutoff=_all)
def local_node_connectivity(
    G: Graph, s: Any, t: Any, flow_func: Any = None, auxiliary: Any = None, residual: Any = None, cutoff: Any = None
) -> int:
    library = G.library()
    ends = library.id(G, s), library.id(G, t)
    if s == t:
        raise NotImplementedError("NetworkX has a flow from a node to itself")
    return alg.node_connectivity(library.snapshot, *ends)


@offer(flow_func=default_flow)
def average_node_connectivity(G: Graph, flow_func: Any = None) -> float:
    library = G.library()
    ids = library.ids(G, G)
    found = [alg.node_connectivity(library.snapshot, u, v) for u, v in _pairs(G, ids)]
    return sum(found) / len(found) if found else 0


@offer(flow_func=default_flow)
def all_pairs_node_connectivity(G: Graph, nbunch: Any = None, flow_func: Any = None) -> dict[Any, dict[Any, int]]:
    nodes = G.nodes if nbunch is None else set(nbunch)
    library = G.library()
    connectivity: dict[Any, dict[Any, int]] = {node: {} for node in nodes}
    for u, v in _pairs(G, nodes):
        found = alg.node_connectivity(library.snapshot, library.id(G, u), library.id(G, v))
        connectivity[u][v] = found
        if not G.is_directed():
            connectivity[v][u] = found
    return connectivity


# --- costs --------------------------------------------------------------------------------------------


@offer()
def min_cost_flow_cost(G: Graph, demand: Any = "demand", capacity: Any = "capacity", weight: Any = "weight") -> int:
    if not G.is_directed():
        raise nx.NetworkXNotImplemented("not implemented for undirected type")
    if len(G) == 0:
        raise nx.NetworkXError("graph has no nodes")
    if G.is_multigraph():
        raise NotImplementedError("the library has one capacity from a node to another")
    demands = [0 if value is MISSING else value for value in G.values(demand)]
    if not all(type(value) is int for value in demands):
        raise NotImplementedError("the demands must be ints")
    library = G.library(weight, 0)
    limits = G.lists.costs_of(G.costs(capacity, math.inf))
    if sum(demands) != 0:
        raise nx.NetworkXUnfeasible("total node demand is not zero")
    ids = library.ids(G, G)
    capacities = {}
    for u, v, place, _ in G.lists.edges():
        limit = limits[place]
        if type(limit) is int and limit >= 0:
            capacities[ids[u], ids[v]] = limit
        elif limit != math.inf:
            raise NotImplementedError("the capacities must be ints from 0 on")
    try:
        return alg.min_cost_flow(library.snapshot, dict(zip(ids, demands, strict=True)), capacities)[0]
    except InvalidValueError:
        raise nx.NetworkXUnfeasible("no flow satisfies all node demands") from None
