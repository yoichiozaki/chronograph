"""The functions that the backend offers, and what NetworkX asks before it calls one."""

from __future__ import annotations

import functools
import inspect
import math
from collections.abc import Callable, Iterable, Mapping
from numbers import Integral
from typing import Any, TypeVar

import networkx as nx
from _chronograph_networkx import version_numbers

from chronograph._native import Snapshot, _Costs
from chronograph._networkx._graph import Converted, Graph, graph_of, unreadable
from chronograph._networkx._worth import worth

#: The version of NetworkX as numbers.
VERSION = version_numbers(nx.__version__)

#: Says why an argument cannot be used; empty if it can.
Check = Callable[[Any], str]
_F = TypeVar("_F", bound=Callable[..., Any])


class _Offered:
    """What is known of an offered function."""

    __slots__ = ("checks", "defaults", "few", "graphs", "names", "needed", "once", "open", "places", "refused")

    def __init__(
        self, parameters: list[inspect.Parameter], graphs: int, checks: Mapping[str, Check], few: str, once: str
    ) -> None:
        named = [parameter for parameter in parameters if parameter.kind is not parameter.VAR_KEYWORD]
        #: The names of the parameters, those that have a place, and those that a call cannot leave out.
        self.names = {parameter.name for parameter in named}
        self.places = [parameter.name for parameter in named if parameter.kind is not parameter.KEYWORD_ONLY]
        self.needed = {parameter.name for parameter in named if parameter.default is parameter.empty}
        self.defaults = {p.name: p.default for p in named if p.default is not p.empty}
        #: Whether the function takes other names as well.
        self.open = len(named) < len(parameters)
        #: Which parameters are graphs.
        self.graphs = self.places[:graphs]
        #: The argument that limits the answer to some nodes, and the one that can be an iterator, if there are any.
        self.few = few
        self.once = once
        self.checks = {name: check for name in self.names if (check := checks.get(name) or _KINDS.get(name))}
        #: Why the function refuses a call that leaves out an argument, for the few whose default it does not take.
        reasons = {name: self.reason(name, value) for name, value in self.defaults.items()}
        self.refused = {name: reason for name, reason in reasons.items() if reason}

    def given(self, args: tuple[Any, ...], kwargs: Mapping[str, Any]) -> dict[str, Any] | None:
        """The arguments of a call by their names; None if the function does not take them."""
        given = {**dict(zip(self.places, args, strict=False)), **kwargs}
        if len(given) < len(args) + len(kwargs) or not self.needed <= given.keys():
            return None
        return given if self.open or given.keys() <= self.names else None

    def reason(self, name: str, value: Any) -> str:
        """Why an argument cannot be used; empty if it can."""
        # If the function refuses the call later on, NetworkX must find the items still there.
        if hasattr(type(value), "__next__") and name != self.once:
            return f"{name}: an iterator can be read only once"
        check = self.checks.get(name)
        return f"{name}: {reason}" if check and (reason := check(value)) else ""

    def refusal(self, args: tuple[Any, ...], kwargs: Mapping[str, Any]) -> str:
        """Why the function cannot take the arguments; empty if it can."""
        given = self.given(args, kwargs)
        if given is None:
            return "the function has other parameters"
        for name in self.graphs:
            graph = given[name]
            if not isinstance(graph, (Snapshot, Graph)):
                if reason := unreadable(graph):
                    return reason
                _forget_failures(graph)
        for name, value in given.items():
            if reason := self.reason(name, value):
                return reason
        return next((reason for name, reason in self.refused.items() if name not in given), "")


_offered: dict[str, _Offered] = {}


class Backend:
    """What NetworkX has loaded for the name ``chronograph``: an attribute for every function that is offered, and
    the hooks of its protocol. What these cannot judge is left to NetworkX, with its errors."""

    @staticmethod
    def can_run(name: str, args: tuple[Any, ...], kwargs: Mapping[str, Any]) -> bool | str:
        """Whether a function can take the arguments, or why not. NetworkX then goes on with the next backend, or
        with itself."""
        try:
            return _offered[name].refusal(args, kwargs) or True
        except Exception as err:
            return f"{type(err).__name__}: {err}"

    @staticmethod
    def should_run(name: str, args: tuple[Any, ...], kwargs: Mapping[str, Any]) -> bool | str:
        """Whether a call is worth the conversion of its graph, or why not. NetworkX asks when the backend is one of
        those it chooses from by itself."""
        try:
            known = _offered[name]
            given = {**known.defaults, **(known.given(args, kwargs) or {})}
            graphs = [given[argument] for argument in known.graphs]
            # The other way round, a version would have to be converted.
            if any(isinstance(graph, (Snapshot, Graph)) for graph in graphs):
                return True
            return worth(name, graphs, given, known.few)
        except Exception as err:
            return f"{type(err).__name__}: {err}"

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
    few: str = "",
    once: str = "",
    since: tuple[int, int] = (3, 6),
    **checks: Check,
) -> Callable[[_F], _F]:
    """Offers a function to NetworkX, by the name that it has there.

    Its parameters are those of the function of NetworkX. The first ``graphs`` of them are graphs, which it gets as
    :class:`~chronograph._networkx._graph.Graph`. What the others can be follows from their names (see ``_KINDS``) or
    is in ``checks``. What only the graph shows raises ``NotImplementedError`` at the call, before anything else: a
    function that yields its results makes a generator then, and does not turn into one. ``few`` is the argument that
    limits the answer to some nodes, if there is one: then NetworkX looks at these alone. ``once`` is the argument that
    can be an iterator: whatever is refused has to be refused before it is read. ``since`` is the first version of
    NetworkX that gives the same results.
    """

    def register(function: _F) -> _F:
        known = _Offered(list(inspect.signature(function).parameters.values()), graphs, checks, few, once)

        @functools.wraps(function)
        def call(*args: Any, **kwargs: Any) -> Any:
            given = list(args)
            for place, argument in enumerate(known.graphs):
                if place < len(given):
                    given[place] = graph_of(given[place])
                else:
                    kwargs[argument] = graph_of(kwargs[argument])
            return function(*given, **kwargs)

        if since <= VERSION:
            own = name or function.__name__
            assert own not in _offered, own
            _offered[own] = known
            setattr(backend, own, call)
        return function

    return register


# --- checks of arguments ------------------------------------------------------------------------------


def absent(what: str) -> Check:
    """For an argument that must be None."""
    return lambda value: "" if value is None else what


def or_none(check: Check) -> Check:
    """The same check for an argument that can be None."""
    return lambda value: "" if value is None else check(value)


#: For the argument ``sort_neighbors`` of the traversals.
unsorted = absent("a function that sorts can only be asked in Python")
#: For the argument ``flow_func``.
default_flow = absent("the algorithm for the flow is not up to the caller")


def anything(value: Any) -> str:
    """For an argument that is handled as NetworkX does it, whatever it is."""
    return ""


def node(value: Any) -> str:
    """For a node."""
    try:
        hash(value)
    except TypeError:
        return "what cannot be hashed is no node and no name"
    return ""


def some_node(value: Any) -> str:
    """The same where NetworkX takes None for something else."""
    return "None is no node" if value is None else node(value)


def attribute(value: Any) -> str:
    """For the name of an attribute."""
    if value is True or value is False:
        return "True and False are no names of attributes"
    return "a function for the weights can only be asked in Python" if callable(value) else node(value)


def named(value: Any) -> str:
    """The same where None is no name."""
    return "None is no name of an attribute" if value is None else attribute(value)


def is_whole(value: Any) -> bool:
    return isinstance(value, (int, Integral))


def whole_number(value: Any) -> str:
    return "" if is_whole(value) else "it must be an int"


def rounds(value: Any) -> str:
    """For a number of rounds after which a calculation ends."""
    return whole_number(value) or ("" if value < 1 << 31 else "nobody waits for so many rounds")


def number(value: Any) -> str:
    # (NaN is not equal to itself.)
    return "" if (is_whole(value) or isinstance(value, float)) and value == value else "it must be an int or a float"


def finite(value: Any) -> str:
    return number(value) or ("" if abs(value) < math.inf else "it must be finite")


def share(value: Any) -> str:
    return number(value) or ("" if 0 <= value <= 1 else "it must be from 0 to 1")


def mapping(value: Any) -> str:
    return "" if isinstance(value, Mapping) else "it must be a mapping"


def a_list(value: Any) -> str:
    return "" if isinstance(value, list) else "it must be a list"


def text(value: Any) -> str:
    return "" if isinstance(value, str) else "it must be a text"


def flag(value: Any) -> str:
    bool(value)
    return ""


def several(value: Any) -> str:
    """For something with items that NetworkX does not always ask for."""
    iter(value)
    return ""


#: What an argument must be, by its name, unless the function says something else. Wrong arguments have their errors in
#: NetworkX, and some that look wrong have results.
_KINDS: dict[str, Check] = {
    **dict.fromkeys(["source", "target", "root", "u", "v", "s", "t", "_s", "_t", "n", "nodeA", "nodeB"], node),
    "default_label": node,
    **dict.fromkeys(["weight", "distance", "capacity", "node_attr"], attribute),
    **dict.fromkeys(["attribute", "demand", "label_name"], named),
    **dict.fromkeys(["cutoff", "depth_limit"], or_none(number)),
    **dict.fromkeys(["alpha", "default_weight", "resolution", "tol"], number),
    **dict.fromkeys(["iterations", "max_iter", "max_iterations"], rounds),
    **dict.fromkeys(["dangling", "e", "nstart", "personalization", "sp"], or_none(mapping)),
    **dict.fromkeys(["algorithm", "strategy", "x", "y"], text),
    **dict.fromkeys(["method", "orientation"], or_none(text)),
    **dict.fromkeys(
        ["count_zeros", "data", "endpoints", "ignore_nan", "include_initial_labels", "invert_weight"], flag
    ),
    **dict.fromkeys(["keys", "normalized", "return_seen", "reverse", "separate_nodes", "wf_improved"], flag),
}


def undirected_simple(G: Graph) -> None:
    """The errors of NetworkX for a graph that has directed or parallel edges."""
    if G.is_multigraph():
        raise nx.NetworkXNotImplemented("not implemented for multigraph type")
    if G.is_directed():
        raise nx.NetworkXNotImplemented("not implemented for directed type")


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


def as_floats(costs: _Costs | None) -> _Costs | None:
    """The costs for a function that calculates with floats. ``NotImplementedError`` if floats do not hold them."""
    if costs is not None and not costs.exact:
        raise NotImplementedError(
            "the function calculates with floats: weights must be finite, whole ones at most 2**53"
        )
    return costs


def missing(nodes: Iterable[Any], G: Graph, message: str) -> None:
    """Raises ``NodeNotFound`` for the first one of ``nodes`` that is not in the graph."""
    for node in nodes:
        if node not in G:
            raise nx.NodeNotFound(message.format(node))
