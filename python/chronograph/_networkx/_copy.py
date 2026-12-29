"""Versions as graphs of NetworkX, for the functions that the backend lacks."""

from __future__ import annotations

from typing import Any

import networkx as nx

from chronograph._interop import to_networkx
from chronograph._native import Snapshot, _is_networkx_graph_of, _kept


def networkx_graph(snapshot: Snapshot) -> Any:
    """What :func:`~chronograph.to_networkx` makes of a version, once for each object of a version.

    The graph stays with this object, and a version never changes. But a function of NetworkX can change its argument
    for a moment or for good, and what it returns can share parts of it with the caller. So the graph is compared
    with the version before it is used again, which takes a fraction of the time of making it.
    """
    if not nx.config.cache_converted_graphs:
        return to_networkx(snapshot)
    kept = _kept(snapshot)
    graph = kept.get("graph")
    if graph is None or not _unchanged(snapshot, graph):
        graph = kept["graph"] = to_networkx(snapshot)
    return graph


def _unchanged(snapshot: Snapshot, graph: Any) -> bool:
    pred = graph._pred if snapshot.directed else None
    return not graph.graph and _is_networkx_graph_of(snapshot, graph._node, graph._adj, pred)
