"""Distance measures, cuts and what lies on a border."""

from __future__ import annotations

import math
from collections.abc import Iterable, Iterator
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._errors import InvalidValueError
from chronograph._networkx._graph import Graph, Library
from chronograph._networkx._offer import VERSION, absent, attribute, offer

# --- distances ----------------------------------------------------------------------------------------


def _reach(G: Graph, weight: Any, places: list[int] | None = None) -> list[tuple[int, Any, float, Any]]:
    costs = None if weight is None else G.costs(weight)
    try:
        return G.lists.reach(costs, list(range(len(G))) if places is None else places)
    except InvalidValueError:
        raise ValueError("Contradictory paths found:", "negative weights?") from None


@offer(weight=attribute)
def eccentricity(G: Graph, v: Any = None, sp: Any = None, weight: Any = None) -> Any:
    if len(G) == 0 and VERSION >= (3, 7):
        raise nx.NetworkXPointlessConcept("Cannot compute eccentricity of a null graph.")
    places = G.bunch(v)
    nodes = [G.nodes[place] for place in places]
    if sp is None:
        try:
            found = [(reached, most) for reached, _, _, most in _reach(G, weight, places)]
        except ValueError:
            # The first node with an error decides which one it is.
            for place in places:
                if _reach(G, weight, [place])[0][0] != len(G):
                    raise _infinite(G) from None
            raise
    else:
        found = []
        for node in nodes:
            try:
                lengths = sp[node]
                reached = len(lengths)
            except TypeError as err:
                raise nx.NetworkXError('Format of "sp" is invalid.') from err
            if reached != len(G):
                raise _infinite(G)
            found.append((reached, max(lengths.values())))
    if any(reached != len(G) for reached, _ in found):
        raise _infinite(G)
    result = {node: most for node, (_, most) in zip(nodes, found, strict=True)}
    return result[v] if v in G else result


def _infinite(G: Graph) -> nx.NetworkXError:
    kind = "digraph is not strongly" if G.is_directed() else "graph is not"
    return nx.NetworkXError(f"Found infinite path length because the {kind} connected")


def _bounds(value: Any) -> str:
    return "the bounds of usebounds are another method" if value is True else ""


@offer(weight=attribute, usebounds=_bounds)
def diameter(G: Graph, e: Any = None, usebounds: Any = False, weight: Any = None) -> Any:
    return max((eccentricity(G, weight=weight) if e is None else e).values())


@offer(weight=attribute, usebounds=_bounds)
def radius(G: Graph, e: Any = None, usebounds: Any = False, weight: Any = None) -> Any:
    return min((eccentricity(G, weight=weight) if e is None else e).values())


@offer(weight=attribute, usebounds=_bounds)
def periphery(G: Graph, e: Any = None, usebounds: Any = False, weight: Any = None) -> list[Any]:
    if e is None:
        e = eccentricity(G, weight=weight)
    most = max(e.values())
    return [node for node in e if e[node] == most]


@offer(weight=attribute, usebounds=_bounds)
def center(G: Graph, e: Any = None, usebounds: Any = False, weight: Any = None) -> list[Any]:
    if e is None:
        if weight is None and not G.is_directed():
            _nodes(G)
        e = eccentricity(G, weight=weight)
    least = min(e.values())
    return [node for node in e if e[node] == least]


@offer(weight=attribute)
def harmonic_diameter(G: Graph, sp: Any = None, *, weight: Any = None) -> float:
    n = len(G)
    if sp is None:
        total = sum(inverse for _, _, inverse, _ in _reach(G, weight))
    else:
        total = 0
        for node in G:
            try:
                lengths = sp[node]
                len(lengths)
            except TypeError as err:
                raise nx.NetworkXError('Format of "sp" is invalid.') from err
            total += sum(1 / length for length in lengths.values() if length != 0)
    if total != 0:
        return n * (n - 1) / total
    return math.inf if n > 1 else math.nan


_unmarked = absent("the values would have to go to the nodes of the graph")


@offer("centroid" if VERSION >= (3, 7) else "barycenter", weight=attribute, attr=_unmarked)
def centroid(G: Graph, weight: Any = None, attr: Any = None, sp: Any = None) -> list[Any]:
    if sp is None:
        if weight is None and not G.is_directed():
            _nodes(G)
            if _is_tree(G):
                return _tree_centroid(G)
        lengths = _totals(G, weight)
    else:
        if weight is not None:
            raise ValueError("Cannot use both sp, weight arguments together")
        lengths = [(node, len(own), sum(own.values())) for node, own in sp.items()]
    least: Any = math.inf
    nodes: list[Any] = []
    for node, reached, total in lengths:
        if reached < len(G):
            raise nx.NetworkXNoPath(
                f"Input graph {G.title()} is disconnected, so every induced subgraph has infinite barycentricity."
            )
        if total < least:
            least, nodes = total, [node]
        elif total == least:
            nodes.append(node)
    return nodes


def _totals(G: Graph, weight: Any) -> Iterable[tuple[Any, int, Any]]:
    """For every node how many nodes it leads to, and the sum of their distances."""
    if weight is None or G.costs(weight).kind == "unsigned":
        return [(node, reached, total) for node, (reached, total, _, _) in zip(G, _reach(G, weight), strict=True)]

    def totals() -> Iterator[tuple[Any, int, Any]]:
        for place, node in enumerate(G):
            # (An error comes with the first node that has it.)
            _reach(G, weight, [place])
            # Of floats, the function `sum` of Python decides whether two sums are the same.
            lengths = G.lists.distances(costs, [place])
            yield node, len(lengths), sum(lengths.values())

    costs = G.costs(weight)
    return totals()


def _nodes(G: Graph) -> None:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("G has no nodes.")


def _is_tree(G: Graph) -> bool:
    return len(G) - 1 == G.edge_count() and G.lists.component_size(0) == len(G)


def _tree_centroid(G: Graph) -> list[Any]:
    """The nodes without which no part has more than half of the nodes: one, or two neighbors, of which the one comes
    first that is nearer to the first node."""
    first = G.nodes[0]
    sizes = dict.fromkeys(G, 1)
    children: dict[Any, list[Any]] = {node: [] for node in G}
    for parent, child in reversed(G.lists.dfs_edges(0)):
        sizes[parent] += sizes[child]
        children[parent].append(child)
    half = len(G) / 2
    while heavy := [child for child in children[first] if sizes[child] > half]:
        first = heavy[0]
    return [first, *(child for child in children[first] if sizes[child] == half)]


@offer("tree_centroid" if VERSION >= (3, 7) else "centroid")
def tree_centroid(G: Graph) -> list[Any]:
    _nodes(G)
    if not _is_tree(G):
        raise nx.NotATree("provided graph is not a tree")
    return _tree_centroid(G)


@offer()
def efficiency(G: Graph, u: Any, v: Any) -> Any:
    for role, node in (("Source", u), ("Target", v)):
        if node not in G:
            raise nx.NodeNotFound(f"{role} {node} is not in G")
    path = G.lists.hop_path(G.place(u), G.place(v))
    return 0 if path is None else 1 / (len(path) - 1)


@offer()
def global_efficiency(G: Graph) -> Any:
    pairs = len(G) * (len(G) - 1)
    if pairs == 0:
        return 0
    return sum(inverse for _, _, inverse, _ in _reach(G, None)) / pairs


@offer()
def local_efficiency(G: Graph) -> float:
    if G.loop_count() or G.is_multigraph():
        raise NotImplementedError("a self-loop makes a node its own neighbor")
    if len(G) == 0:
        raise ZeroDivisionError("division by zero")
    return alg.local_efficiency(G.library().snapshot)


@offer(weight=attribute)
def wiener_index(G: Graph, weight: Any = None) -> Any:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Connectivity is undefined for the null graph.")
    parts = len(G.lists.strong_components()) if G.is_directed() else G.lists.component_count()
    if parts != 1:
        return math.inf
    total = sum(total for _, total, _, _ in _reach(G, weight))
    return total if G.is_directed() else total / 2


def _resistors(G: Graph, weight: Any, invert_weight: Any) -> Library:
    """A version with the resistances of the edges, 1 if ``weight`` is None."""
    if G.is_multigraph():
        raise NotImplementedError("the library has one resistor between two nodes")
    if weight is None:
        return G.library()
    if not invert_weight:
        raise NotImplementedError("the library has weights that are resistances")
    # (Without the attribute, NetworkX has a KeyError.)
    costs = G.costs(weight, 0)
    if costs.zero or not costs.exact:
        raise NotImplementedError("every edge must have a resistance greater than 0 that a float holds")
    return G.library(weight, 0)


@offer(weight=attribute)
def resistance_distance(
    G: Graph, nodeA: Any = None, nodeB: Any = None, weight: Any = None, invert_weight: Any = True
) -> Any:
    if len(G) == 0:
        raise nx.NetworkXError("Graph G must contain at least one node.")
    if G.lists.component_count() != 1:
        raise nx.NetworkXError("Graph G must be strongly connected.")
    for name, node in (("A", nodeA), ("B", nodeB)):
        if node is not None and node not in G:
            raise nx.NetworkXError(f"Node {name} is not in graph G.")
    if nodeA is None or nodeB is None:
        raise NotImplementedError("the distances of all nodes come from one matrix")
    library = _resistors(G, weight, invert_weight)
    return alg.resistance_distance(
        library.snapshot, library.id(G, nodeA), library.id(G, nodeB), weighted=library.weighted
    )


@offer(weight=attribute)
def effective_graph_resistance(G: Graph, weight: Any = None, invert_weight: Any = True) -> float:
    if len(G) == 0:
        raise nx.NetworkXError("Graph G must contain at least one node.")
    if G.lists.component_count() != 1:
        return math.inf
    library = _resistors(G, weight, invert_weight)
    return alg.effective_graph_resistance(library.snapshot, weighted=library.weighted)


@offer(weight=attribute)
def kemeny_constant(G: Graph, *, weight: Any = None) -> float:
    if len(G) == 0:
        raise nx.NetworkXError("Graph G must contain at least one node.")
    if G.lists.component_count() != 1:
        raise nx.NetworkXError("Graph G must be connected.")
    costs = None if weight is None else G.costs(weight)
    if costs is not None:
        if costs.negative:
            raise nx.NetworkXError("The weights of graph G must be nonnegative.")
        if costs.zero or not costs.exact:
            raise NotImplementedError("the weights must be greater than 0 and exact as floats")
    library = G.library(weight, total=True)
    return alg.kemeny_constant(library.snapshot, weighted=library.weighted)


# --- cuts ---------------------------------------------------------------------------------------------


def _marked(G: Graph, nodes: Any) -> list[int]:
    """The places of the nodes of an iterable that are in the graph, each once, in the order of a set."""
    return [G.place(node) for node in {node for node in nodes if node in G}]


def _known(G: Graph, nodes: Any) -> list[int]:
    return [place for node in set(nodes) if (place := G.find(node)) is not None]


@offer(weight=attribute)
def cut_size(G: Graph, S: Any, T: Any = None, weight: Any = None) -> Any:
    costs = None if weight is None else G.costs(weight)
    first = _marked(G, S)
    size = G.lists.boundary(costs, first, None if T is None else _known(G, T))
    if G.is_directed():
        size += G.lists.boundary(costs, _marked(G, T), _known(G, S))
    return size


@offer(weight=attribute)
def volume(G: Graph, S: Any, weight: Any = None) -> Any:
    costs = None if weight is None else G.costs(weight)
    degrees = G.lists.degrees(costs, "out" if G.is_directed() else "both")
    if S in G:
        # NetworkX has one degree for one node, and goes through it.
        iter(degrees[G.place(S)])
    return sum(degrees[place] for place in G.bunch(S))


@offer(weight=attribute)
def normalized_cut_size(G: Graph, S: Any, T: Any = None, weight: Any = None) -> Any:
    if T is None:
        T = set(G) - set(S)
    size = cut_size(G, S, T, weight)
    return size * (1 / volume(G, S, weight) + 1 / volume(G, T, weight))


@offer(weight=attribute)
def conductance(G: Graph, S: Any, T: Any = None, weight: Any = None) -> Any:
    if T is None:
        T = set(G) - set(S)
    size = cut_size(G, S, T, weight)
    return size / min(volume(G, S, weight), volume(G, T, weight))


@offer(weight=attribute)
def edge_expansion(G: Graph, S: Any, T: Any = None, weight: Any = None) -> Any:
    if T is None:
        T = set(G) - set(S)
    return cut_size(G, S, T, weight) / min(len(S), len(T))


@offer(weight=attribute)
def mixing_expansion(G: Graph, S: Any, T: Any = None, weight: Any = None) -> Any:
    return cut_size(G, S, T, weight) / (2 * G.edge_count())


@offer()
def node_expansion(G: Graph, S: Any) -> float:
    return len({node for own in S for node in G.lists.neighbors(G.neighbor_place(own))}) / len(S)


@offer()
def boundary_expansion(G: Graph, S: Any) -> float:
    return len(node_boundary(G, S)) / len(S)


@offer()
def node_boundary(G: Graph, nbunch1: Any, nbunch2: Any = None) -> set[Any]:
    own = {node for node in nbunch1 if node in G}
    around = {node for inner in own for node in G.lists.neighbors(G.place(inner))} - own
    return around if nbunch2 is None else around & set(nbunch2)


def _plain(what: str) -> Any:
    return lambda value: f"the edges come without their {what}" if value is not False else ""


@offer(data=_plain("attributes"), keys=_plain("keys"))
def edge_boundary(
    G: Graph, nbunch1: Any, nbunch2: Any = None, data: Any = False, keys: Any = False, default: Any = None
) -> Iterator[tuple[Any, Any]]:
    # The order of a set, as in NetworkX.
    own = {node for node in nbunch1 if node in G}
    other = None if nbunch2 is None else set(nbunch2)

    def edges() -> Iterator[tuple[Any, Any]]:
        seen = set()
        for u in own:
            for v in G.lists.parallel_neighbors(G.place(u)):
                if G.is_directed() or v not in seen:
                    yield u, v
            seen.add(u)

    if other is None:
        return (edge for edge in edges() if (edge[0] in own) ^ (edge[1] in own))
    return ((u, v) for u, v in edges() if (u in own and v in other) or (v in own and u in other))
