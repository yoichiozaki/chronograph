"""The functions that the backend offers, and what NetworkX asks before it calls one."""

from __future__ import annotations

import functools
import inspect
import math
from collections.abc import Callable, Iterable, Mapping
from typing import Any, TypeVar

import networkx as nx

from chronograph._native import Snapshot
from chronograph._networkx._graph import Converted, Graph, graph_of, unreadable
from chronograph._networkx._worth import worth

#: The version of NetworkX as numbers.
VERSION = tuple(int("".join(filter(str.isdigit, part)) or 0) for part in nx.__version__.split(".")[:2])

#: Says why an argument cannot be used; empty if it can.
Check = Callable[[Any], str]
_F = TypeVar("_F", bound=Callable[..., Any])


class _Offered:
    """What is known of an offered function."""

    __slots__ = ("checks", "few", "graph", "graphs")

    def __init__(
        self,
        graphs: list[tuple[int, str]],
        checks: list[tuple[int, str, Any, Check]],
        few: tuple[int, str] | None,
        graph: Check | None,
    ) -> None:
        #: Where the arguments with graphs are, and their names.
        self.graphs = graphs
        #: Where the arguments that have a check are, their names and their defaults.
        self.checks = checks
        #: Where the argument is that limits the answer to some nodes, if there is one.
        self.few = few
        #: A check of the graph itself.
        self.graph = graph


_offered: dict[str, _Offered] = {}


def _argument(args: tuple[Any, ...], kwargs: Mapping[str, Any], place: int, name: str, default: Any = None) -> Any:
    return args[place] if place < len(args) else kwargs.get(name, default)


class Backend:
    """What NetworkX has loaded for the name ``chronograph``: an attribute for every function that is offered, and
    the hooks of its protocol."""

    @staticmethod
    def can_run(name: str, args: tuple[Any, ...], kwargs: Mapping[str, Any]) -> bool | str:
        """Whether a function can take the arguments, or why not. NetworkX then goes on with the next backend, or
        with itself."""
        known = _offered[name]
        for place, argument in known.graphs:
            graph = _argument(args, kwargs, place, argument)
            if isinstance(graph, (Snapshot, Graph)):
                continue
            if reason := unreadable(graph) or (known.graph(graph) if known.graph else ""):
                return reason
            _forget_failures(graph)
        for place, argument, default, check in known.checks:
            if reason := check(_argument(args, kwargs, place, argument, default)):
                return reason
        return True

    @staticmethod
    def should_run(name: str, args: tuple[Any, ...], kwargs: Mapping[str, Any]) -> bool | str:
        """Whether a call is worth the conversion of its graph, or why not. NetworkX asks when the backend is one of
        those it chooses from by itself."""
        known = _offered[name]
        if known.few and _argument(args, kwargs, *known.few) is not None:
            return "NetworkX looks at a few nodes, the backend at all"
        return worth(name, _argument(args, kwargs, *known.graphs[0]))

    @staticmethod
    def convert_from_nx(
        graph: Any,
        edge_attrs: Mapping[Any, Any] | None = None,
        node_attrs: Mapping[Any, Any] | None = None,
        preserve_edge_attrs: bool = False,
        preserve_node_attrs: bool = False,
        preserve_graph_attrs: bool = False,
        name: str | None = None,
        graph_name: str | None = None,
    ) -> Any:
        """The graph as the functions of the backend take it."""
        if isinstance(graph, (Snapshot, Graph)):
            return graph
        if reason := unreadable(graph):
            raise NotImplementedError(reason)
        if hasattr(graph, "_graph"):
            # A view does not learn that its graph has changed, so what NetworkX kept in it would grow old.
            graph.__networkx_cache__ = None
        return Converted.of(graph, edge_attrs, node_attrs, preserve_edge_attrs, preserve_node_attrs)

    @staticmethod
    def convert_to_nx(result: Any, *, name: str | None = None) -> Any:
        """A version as a graph of NetworkX, for the functions that the backend lacks, and any other object
        as it is."""
        from chronograph._networkx._copy import networkx_graph

        return networkx_graph(result) if isinstance(result, Snapshot) else result


backend = Backend()


def _forget_failures(graph: Any) -> None:
    """Drops what NetworkX remembers of conversions that failed: all of them were interrupted, or ran out of time,
    and the next one need not fail."""
    cache = getattr(graph, "__networkx_cache__", None)
    kept = (cache.get("backends", {}).get("chronograph") if cache else None) or {}
    for key, value in list(kept.items()):
        if isinstance(value, str):
            kept.pop(key, None)


def offer(
    name: str | None = None,
    *,
    graphs: int = 1,
    few: str | None = None,
    graph: Check | None = None,
    since: tuple[int, int] = (3, 6),
    **checks: Check,
) -> Callable[[_F], _F]:
    """Offers a function to NetworkX, by the name that it has there.

    Its parameters are those of the function of NetworkX. The first ``graphs`` of them are graphs, which it gets as
    :class:`~chronograph._networkx._graph.Graph`. ``checks`` say of other arguments why they cannot be used. What
    only the graph shows raises ``NotImplementedError`` at the call: a function that yields its results makes a
    generator then, and does not turn into one. ``graph`` is a check of the graph that NetworkX has. ``few`` is the
    argument that limits the answer to some nodes, if there is one: then NetworkX looks at these alone. ``since`` is
    the first version of NetworkX that gives the same results.
    """

    def register(function: _F) -> _F:
        parameters = list(inspect.signature(function).parameters.values())
        names = [parameter.name for parameter in parameters]

        @functools.wraps(function)
        def call(*args: Any, **kwargs: Any) -> Any:
            given = list(args)
            for place, argument in known.graphs:
                if place < len(given):
                    given[place] = graph_of(given[place])
                else:
                    kwargs[argument] = graph_of(kwargs[argument])
            return function(*given, **kwargs)

        known = _Offered(
            list(enumerate(names[:graphs])),
            [(names.index(key), key, parameters[names.index(key)].default, check) for key, check in checks.items()],
            None if few is None else (names.index(few), few),
            graph,
        )
        if since <= VERSION:
            own = name or function.__name__
            assert own not in _offered, own
            _offered[own] = known
            setattr(backend, own, call)
        return function

    return register


# --- checks of arguments ------------------------------------------------------------------------------


def attribute(value: Any) -> str:
    """For the name of an attribute."""
    return "a function for the weights can only be asked in Python" if callable(value) else ""


def absent(what: str) -> Check:
    """For an argument that must be None."""
    return lambda value: "" if value is None else what


#: For the argument ``sort_neighbors`` of the traversals.
unsorted = absent("sort_neighbors can only be asked in Python")
#: For the argument ``flow_func``.
default_flow = absent("the algorithm for the flow is not up to the caller")


def undirected_simple(G: Graph) -> None:
    """The errors of NetworkX for a graph that has directed or parallel edges."""
    if G.is_multigraph():
        raise nx.NetworkXNotImplemented("not implemented for multigraph type")
    if G.is_directed():
        raise nx.NetworkXNotImplemented("not implemented for directed type")


_HIDDEN = "NetworkX reads the attribute 'weight' here, but does not tell a backend"


def _weights(graph: Any) -> Iterable[Any]:
    """The weights that a graph of NetworkX has. (Those of a version are known.)"""
    if isinstance(graph, (Snapshot, Graph)):
        return ()
    return (value for _, _, value in graph.edges(data="weight", default=1))


def unweighted(graph: Any) -> str:
    """For a function that reads the attribute ``"weight"`` without saying so."""
    return "" if all(type(value) in (int, float) and value == 1 for value in _weights(graph)) else _HIDDEN


def no_weight_of_0(graph: Any) -> str:
    """The same if it only asks where the weight is 0."""
    return "" if all(type(value) in (int, float) and value > 0 for value in _weights(graph)) else _HIDDEN


# --- arguments and errors -----------------------------------------------------------------------------


def whole(limit: Any) -> int | None:
    """For a limit that is compared as ``count < limit`` how many whole numbers from 0 on are below it; None if
    there are more than anybody counts to."""
    if limit is None or limit == math.inf:
        return None
    if limit != limit or limit <= 0:
        return 0
    count = math.ceil(limit)
    return count if count < 1 << 62 else None


def missing(nodes: Iterable[Any], G: Graph, message: str) -> None:
    """Raises ``NodeNotFound`` for the first one of ``nodes`` that is not in the graph."""
    for node in nodes:
        if node not in G:
            raise nx.NodeNotFound(message.format(node))
