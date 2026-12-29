"""Graphs as the functions of the backend see them: a converted NetworkX graph, or a version."""

from __future__ import annotations

import weakref
from collections.abc import Iterable, Iterator, Mapping
from typing import Any

import networkx as nx

from chronograph._native import Snapshot, _Attribute, _Costs, _kept, _Lists

#: What stands for the value of an attribute that a node does not have.
MISSING: Any = object()


class Graph:
    """What the functions of the backend take for ``G``.

    Its nodes have places, from 0 on in the order of the graph. ``lists`` has the neighbors of each in their
    order, and the native functions that go through them. ``columns`` and ``libraries`` keep what has been asked for.
    """

    __slots__ = ("_columns", "_libraries", "lists")
    #: By this, NetworkX knows whose graph it has.
    __networkx_backend__ = "chronograph"

    def __init__(
        self,
        lists: _Lists,
        columns: dict[Any, _Attribute] | None = None,
        libraries: dict[tuple[_Costs | None, bool], Library] | None = None,
    ) -> None:
        self.lists = lists
        self._columns: dict[Any, _Attribute] = {} if columns is None else columns
        self._libraries: dict[tuple[_Costs | None, bool], Library] = {} if libraries is None else libraries

    @property
    def nodes(self) -> list[Any]:
        """The nodes in order."""
        raise NotImplementedError

    def find(self, node: Any) -> int | None:
        """The place of ``node``, None if it is none; ``TypeError`` if it cannot be one."""
        raise NotImplementedError

    def costs(self, attribute: Any, default: Any = 1) -> _Costs:
        """The costs of the edges in an attribute, ``default`` without it. ``NotImplementedError`` if there is a
        value among them that is no int or float. None is a name like any other here, as it is for NetworkX."""
        return self._column(attribute).costs(default)

    def weights(self, attribute: Any) -> _Costs | None:
        """The same for a function that says what None means: that each edge counts 1. So does None here."""
        return None if attribute is None else self.costs(attribute)

    def _column(self, attribute: Any) -> _Attribute:
        """What the edges have in an attribute."""
        column = self._columns.get(attribute)
        if column is None:
            column = self._columns[attribute] = self._read(attribute)
        return column

    def _read(self, attribute: Any) -> _Attribute:
        raise NotImplementedError

    def values(self, attribute: Any) -> list[Any]:
        """The values of an attribute of the nodes, :data:`MISSING` without it."""
        return [own.get(attribute, MISSING) for own in self.node_data()]

    def edge_data(self) -> list[Any]:
        """The attributes of the (parallel) edges by place."""
        raise NotImplementedError

    def edge_keys(self) -> list[Any]:
        """The keys of the parallel edges by place."""
        raise NotImplementedError

    def node_data(self) -> list[Any]:
        """The attributes of the nodes in order."""
        raise NotImplementedError

    def empty_graph(self) -> Any:
        """A graph of NetworkX of the same class with the same attributes, but without nodes."""
        raise NotImplementedError

    def title(self) -> str:
        """What ``str`` says of the graph."""
        raise NotImplementedError

    def library(self, costs: _Costs | None = None, *, total: bool = False) -> Library:
        """The graph for the functions of :mod:`chronograph.algorithms`, with these costs as its weights or 1:
        those of parallel edges are added up with ``total``, otherwise the least one counts.
        ``NotImplementedError`` if they are no weights of a version."""
        total = total and self.is_multigraph()
        library = self._libraries.get((costs, total))
        if library is None:
            version = self.lists.version(costs, total=total)
            library = Library(version, self.nodes, costs is not None or total)
            self._libraries[costs, total] = library
        return library

    def loop_count(self) -> int:
        """The number of (parallel) self-loops."""
        return self.lists.loop_count

    def edge_count(self) -> int:
        """The number of (parallel) edges."""
        slots = self.lists.slot_count
        # Without directions, an edge is in the lists of both of its ends, and a self-loop once.
        return slots if self.is_directed() else (slots + self.loop_count()) // 2

    def is_directed(self) -> bool:
        return self.lists.directed

    def is_multigraph(self) -> bool:
        return self.lists.multigraph

    def __len__(self) -> int:
        return len(self.lists)

    def __iter__(self) -> Iterator[Any]:
        return iter(self.nodes)

    def __contains__(self, node: object) -> bool:
        try:
            return self.find(node) is not None
        except TypeError:
            return False

    def place(self, node: Any) -> int:
        """The place of ``node``; ``KeyError`` if it is none, as ``G[node]`` has it."""
        place = self.find(node)
        if place is None:
            raise KeyError(node)
        return place

    def neighbor_place(self, node: Any) -> int:
        """The place of ``node``, with the error of ``G.neighbors(node)`` if it is none."""
        place = self.find(node)
        if place is None:
            kind = "digraph" if self.is_directed() else "graph"
            raise nx.NetworkXError(f"The node {node} is not in the {kind}.")
        return place

    def bunch(self, nodes: Any = None) -> list[int]:
        """The places of the nodes that ``G.nbunch_iter(nodes)`` gives: all for None, a single node, or those
        of an iterable that are in the graph, with the same errors."""
        return list(self.each_of(nodes))

    def each_of(self, nodes: Any) -> Iterator[int]:
        """The same one after the other: an error comes behind the nodes before it."""
        if nodes is None:
            yield from range(len(self))
            return
        if nodes in self:
            yield self.place(nodes)
            return
        node = None
        try:
            for node in nodes:
                place = self.find(node)
                if place is not None:
                    yield place
        except TypeError as err:
            message = str(err)
            if "hashable" in message:
                raise nx.NetworkXError(f"Node {node} in sequence nbunch is not a valid node.") from err
            if "object is not iterable" in message:
                raise nx.NetworkXError(f"Node {nodes} is not in the graph.") from err
            if "iter" in message:
                raise nx.NetworkXError("nbunch is not a node or a sequence of nodes.") from err
            raise


class Converted(Graph):
    """A NetworkX graph as it was when it was converted.

    NetworkX says which attributes a function will ask for, but not always all of them. The others are read from the
    graph when they are asked for.
    """

    __slots__ = (
        "__weakref__",
        "_attributes",
        "_class",
        "_data",
        "_graph",
        "_keys",
        "_node_data",
        "_nodes",
        "_places",
        "_values",
    )

    def __init__(self, graph: Any, *, edge_data: bool, node_data: bool) -> None:
        self._nodes: list[Any] = list(graph._node)
        self._places = {node: place for place, node in enumerate(self._nodes)}
        self._graph = weakref.ref(graph)
        lists, self._data, self._keys = self._lists_of(graph, edge_data)
        super().__init__(lists)
        self._node_data: list[Any] | None = list(graph._node.values()) if node_data else None
        self._values: dict[Any, list[Any]] = {}
        self._class: Any = type(graph)
        self._attributes: Mapping[Any, Any] = graph.graph

    @staticmethod
    def of(
        graph: Any,
        edge_attrs: Mapping[Any, Any] | None,
        node_attrs: Mapping[Any, Any] | None,
        keep_edge_attrs: bool,
        keep_node_attrs: bool,
    ) -> Converted:
        """Converts ``graph`` with some attributes, or all of them."""
        converted = Converted(
            graph, edge_data=keep_edge_attrs or bool(edge_attrs), node_data=keep_node_attrs or bool(node_attrs)
        )
        for attribute in edge_attrs or ():
            converted._column(attribute)
        for attribute in node_attrs or ():
            converted.values(attribute)
        if not keep_edge_attrs:
            converted._data = None
        if not keep_node_attrs:
            converted._node_data = None
        return converted

    def __reduce__(self) -> tuple[Any, ...]:
        # NetworkX keeps the conversion in the graph, and so do copies and pickles of the graph. None there
        # means that there is none.
        return type(None), ()

    def _lists_of(self, graph: Any, data: bool) -> tuple[_Lists, list[Any] | None, list[Any] | None]:
        return _Lists.of_networkx(
            self._nodes,
            self._places,
            graph._adj,
            graph._pred if graph.is_directed() else None,
            multigraph=graph.is_multigraph(),
            data=data,
        )

    def _original(self) -> Any:
        """The graph that has been converted, if its nodes are still the same."""
        graph = self._graph()
        if graph is None or list(graph._node) != self._nodes:
            raise NotImplementedError("the graph is no longer the one that was converted")
        return graph

    @property
    def nodes(self) -> list[Any]:
        return self._nodes

    def find(self, node: Any) -> int | None:
        return self._places.get(node)

    def _read(self, attribute: Any) -> _Attribute:
        return self.lists.attribute(self.edge_data(), attribute)

    def values(self, attribute: Any) -> list[Any]:
        values = self._values.get(attribute)
        if values is None:
            values = self._values[attribute] = super().values(attribute)
        return values

    def edge_data(self) -> list[Any]:
        if self._data is not None:
            return self._data
        lists, data, _ = self._lists_of(self._original(), True)
        if data is None or not lists.same_edges(self.lists):
            raise NotImplementedError("the graph is no longer the one that was converted")
        return data

    def edge_keys(self) -> list[Any]:
        assert self._keys is not None
        return self._keys

    def node_data(self) -> list[Any]:
        return list(self._original()._node.values()) if self._node_data is None else self._node_data

    def empty_graph(self) -> Any:
        graph = self._class()
        graph.graph.update(self._attributes)
        return graph

    def title(self) -> str:
        return str(self._original())


class Version(Graph):
    """A version. As a NetworkX graph it is what :func:`~chronograph.to_networkx` makes of it: its nodes are its
    IDs in their order, and its weights are the attribute ``"weight"`` of its edges.

    What the backend makes of a version stays with it, unless NetworkX is told to keep nothing.
    """

    __slots__ = ("_nodes", "_weights", "snapshot")

    def __init__(self, snapshot: Snapshot) -> None:
        kept = _kept(snapshot) if nx.config.cache_converted_graphs else {}
        if "weights" not in kept:
            lists = _Lists.of_version(snapshot)
            kept.update(lists=lists, columns={}, libraries={}, weights=lists.version_weights())
        super().__init__(kept["lists"], kept["columns"], kept["libraries"])
        self.snapshot = snapshot
        self._weights: _Costs = kept["weights"]
        self._nodes: list[str] | None = None

    @property
    def nodes(self) -> list[Any]:
        if self._nodes is None:
            self._nodes = self.snapshot.nodes()
        return self._nodes

    def find(self, node: Any) -> int | None:
        hash(node)
        return self.lists.place(node)

    def _data(self) -> list[tuple[Any, ...]]:
        """The edges as tuples that end with their weights and attributes."""
        if self.is_multigraph():
            return list(self.snapshot.parallel_edges(data=True))
        return list(self.snapshot.edges(data=True))

    def _check_weight(self) -> None:
        if self.snapshot.has_attributes and not self._column("weight").nowhere:
            raise NotImplementedError("the version has an edge attribute with the name 'weight' beside its weights")

    def costs(self, attribute: Any, default: Any = 1) -> _Costs:
        if attribute == "weight":
            self._check_weight()
            return self._weights
        return super().costs(attribute, default)

    def _read(self, attribute: Any) -> _Attribute:
        # (The names of attributes are text.)
        if isinstance(attribute, str):
            return self.lists.version_attribute(self.snapshot, attribute)
        return self.lists.no_attribute()

    def edge_data(self) -> list[Any]:
        self._check_weight()
        made = [{**edge[-1], "weight": edge[-2]} for edge in self._data()]
        if not self.is_directed():
            # Their places are those of the edges as the first of their ends has them.
            data: list[Any] = [None] * self.lists.slot_count
            places = [place for _, _, first, count in self.lists.edges() for place in range(first, first + count)]
            for place, own in zip(places, made, strict=True):
                data[place] = own
            return data
        return made

    def node_data(self) -> list[Any]:
        return [own for _, own in self.snapshot.nodes(data=True)]

    def empty_graph(self) -> Any:
        if self.is_multigraph():
            return nx.MultiDiGraph() if self.is_directed() else nx.MultiGraph()
        return nx.DiGraph() if self.is_directed() else nx.Graph()

    def title(self) -> str:
        return f"{type(self.empty_graph()).__name__} with {len(self)} nodes and {self.edge_count()} edges"

    def edge_keys(self) -> list[Any]:
        return self.lists.version_keys()

    def library(self, costs: _Costs | None = None, *, total: bool = False) -> Library:
        if (costs is None or costs is self._weights) and not (total and self.is_multigraph()):
            return Library(self.snapshot, None, costs is not None)
        return super().library(costs, total=total)


class Library:
    """A graph for the functions of :mod:`chronograph.algorithms`: the version ``snapshot``, whose weights count if
    ``weighted``, and what its IDs stand for."""

    __slots__ = ("_nodes", "_width", "snapshot", "weighted")

    def __init__(self, snapshot: Snapshot, nodes: list[Any] | None, weighted: bool) -> None:
        self.snapshot = snapshot
        self.weighted = weighted
        # None: the IDs are the nodes.
        self._nodes = nodes
        self._width = len(str(max(0, len(snapshot) - 1)))

    def id(self, G: Graph, node: Any) -> str:
        """The ID of a node; ``KeyError`` if it is none."""
        place = G.place(node)
        return node if self._nodes is None else f"{place:0{self._width}}"

    def ids(self, G: Graph, nodes: Iterable[Any]) -> list[str]:
        return [self.id(G, node) for node in nodes]

    def node(self, id: str) -> Any:
        """The node that an ID stands for."""
        return id if self._nodes is None else self._nodes[int(id)]

    def nodes(self, ids: Iterable[str]) -> list[Any]:
        if self._nodes is None:
            return list(ids)
        nodes = self._nodes
        return [nodes[int(id)] for id in ids]

    def dict(self, values: Mapping[str, Any]) -> dict[Any, Any]:
        """A result by ID as one by node."""
        if self._nodes is None:
            return dict(values)
        if len(values) == len(self._nodes):
            return dict(zip(self._nodes, values.values(), strict=True))
        nodes = self._nodes
        return {nodes[int(id)]: value for id, value in values.items()}


#: What a class of graphs must not do in a way of its own, for its adjacency to be read as it is.
_READ = [
    "__contains__",
    "__getitem__",
    "__iter__",
    "__len__",
    "_adj",
    "adj",
    "adjacency",
    "degree",
    "edges",
    "get_edge_data",
    "has_edge",
    "has_node",
    "in_degree",
    "in_edges",
    "is_directed",
    "is_multigraph",
    "nbunch_iter",
    "neighbors",
    "nodes",
    "number_of_edges",
    "number_of_nodes",
    "order",
    "out_degree",
    "out_edges",
    "pred",
    "predecessors",
    "size",
    "succ",
    "successors",
]
_readable: weakref.WeakKeyDictionary[type, str] = weakref.WeakKeyDictionary()


def unreadable(graph: Any) -> str:
    """Why the backend does not convert a graph; empty if it does."""
    kind = type(graph)
    reason = _readable.get(kind)
    if reason is None:
        bases = (nx.MultiDiGraph, nx.MultiGraph, nx.DiGraph, nx.Graph)
        base = next((base for base in bases if issubclass(kind, base)), None)
        if base is None:
            reason = f"{kind.__name__} is no graph of NetworkX"
        else:
            own = [name for name in _READ if getattr(kind, name, None) is not getattr(base, name, None)]
            reason = f"the class {kind.__name__} has {', '.join(own)} of its own" if own else ""
        _readable[kind] = reason
    return reason


def graph_of(graph: Any) -> Graph:
    """What a function of the backend works on, for an argument that NetworkX passes to it."""
    if isinstance(graph, Graph):
        return graph
    if isinstance(graph, Snapshot):
        return Version(graph)
    raise TypeError(f"{type(graph).__name__} is neither a version nor a graph that the backend has converted")
