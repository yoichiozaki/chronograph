"""The backend ``chronograph`` of NetworkX (see ``docs/networkx.md``).

NetworkX loads :data:`backend` by the entry point ``networkx.backends`` when it is asked for the first time. Every
module here offers functions by the decorator :func:`~chronograph._networkx._offer.offer`, with the parameters,
results and errors of NetworkX.
"""

from __future__ import annotations

import functools
from typing import Any

import networkx as nx

from chronograph._networkx import (
    _centrality,
    _community,
    _components,
    _cycles,
    _dag,
    _distance,
    _flow,
    _links,
    _paths,
    _structure,
    _traversal,
)
from chronograph._networkx._offer import VERSION, backend

del _centrality, _community, _components, _cycles, _dag, _distance, _flow, _links, _paths, _structure, _traversal

if VERSION < (3, 6):
    raise ImportError("the backend chronograph needs NetworkX 3.6 or later")

__all__ = ["backend"]


def _tell_changes(name: str) -> None:
    """Lets a function of NetworkX that changes its graph say so to the backends, if it does not. Without that, they
    go on with what they have converted before."""
    known = nx.utils.backends._registered_algorithms[name]
    known = getattr(known, "__wrapped__", known)
    function = known.orig_func
    if "_clear_cache" in function.__code__.co_names:
        return

    @functools.wraps(function)
    def change(G: Any, *args: Any, **kwargs: Any) -> Any:
        try:
            return function(G, *args, **kwargs)
        finally:
            nx._clear_cache(G)

    known.orig_func = change


# (These two have done it since NetworkX 3.7.)
_tell_changes("remove_node_attributes")
_tell_changes("remove_edge_attributes")
