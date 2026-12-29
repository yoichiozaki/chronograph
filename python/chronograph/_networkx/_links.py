"""How alike nodes are, what can be said about missing edges, and other measures of structure."""

from __future__ import annotations

import warnings
from collections.abc import Callable, Iterable, Iterator
from itertools import islice
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._native import _simrank_similarity
from chronograph._networkx._graph import MISSING, Graph, Library, Version
from chronograph._networkx._offer import attribute, offer, unweighted

_INEXACT = "the function calculates with floats, which do not hold every weight beyond 2**53"


# --- missing edges ------------------------------------------------------------------------------------


def _twice(ebunch: Any) -> str:
    """NetworkX goes through the pairs twice, and finds none the second time in an iterator."""
    return "an iterator can be read only once" if ebunch is not None and iter(ebunch) is ebunch else ""


def _non_edges(G: Graph) -> Iterator[tuple[Any, Any]]:
    """The pairs that are no edges in the order of the sets of NetworkX."""
    nodes = set(G)
    while nodes:
        u = nodes.pop()
        for v in nodes - set(G.lists.neighbors(G.place(u))):
            yield u, v


def _predicted(
    G: Graph, ebunch: Any, scores: Callable[[Any, list[tuple[Any, Any]]], Iterable[Any]]
) -> Iterator[tuple[Any, Any, Any]]:
    """The pairs with their scores, which come for many at a time."""
    if ebunch is None:
        pairs = _non_edges(G)
    else:
        for pair in ebunch:
            for node in pair:
                if node not in G:
                    raise nx.NodeNotFound(f"Node {node} not in G.")
        pairs = iter(ebunch)
    library = G.library()

    def predicted() -> Iterator[tuple[Any, Any, Any]]:
        while some := [(u, v) for u, v in islice(pairs, 1000)]:
            for (u, v), score in zip(some, scores(library, some), strict=True):
                yield u, v, score

    return predicted()


def _library_scores(G: Graph, function: Callable[..., Any]) -> Callable[[Any, list[tuple[Any, Any]]], Iterable[Any]]:
    def scores(library: Any, pairs: list[tuple[Any, Any]]) -> Iterable[Any]:
        found = function(library.snapshot, [(library.id(G, u), library.id(G, v)) for u, v in pairs])
        # (Without a common neighbor, NetworkX has the integer 0.)
        return [score or 0 for _, _, score in found]

    return scores


@offer(ebunch=lambda value: _different(value), alpha=lambda value: "" if 0 <= value <= 1 else "alpha is no share")
def common_neighbor_centrality(G: Graph, ebunch: Any = None, alpha: Any = 0.8) -> Iterator[tuple[Any, Any, Any]]:
    def scores(library: Any, pairs: list[tuple[Any, Any]]) -> Iterable[Any]:
        own = [(library.id(G, u), library.id(G, v)) for u, v in pairs]
        found = [score for _, _, score in alg.common_neighbor_centrality(library.snapshot, own, alpha=alpha)]
        return [round(score) for score in found] if alpha == 1 else found

    return _predicted(G, ebunch, scores)


def _different(ebunch: Any) -> str:
    if reason := _twice(ebunch):
        return reason
    same = ebunch is not None and any(len(pair) == 2 and pair[0] == pair[1] for pair in ebunch)
    return "a node is no other node" if same else ""


@offer(ebunch=_different)
def resource_allocation_index(G: Graph, ebunch: Any = None) -> Iterator[tuple[Any, Any, Any]]:
    return _predicted(G, ebunch, _library_scores(G, alg.resource_allocation_index))


@offer(ebunch=_different)
def adamic_adar_index(G: Graph, ebunch: Any = None) -> Iterator[tuple[Any, Any, Any]]:
    return _predicted(G, ebunch, _library_scores(G, alg.adamic_adar_index))


@offer(ebunch=_different)
def jaccard_coefficient(G: Graph, ebunch: Any = None) -> Iterator[tuple[Any, Any, Any]]:
    def scores(library: Any, pairs: list[tuple[Any, Any]]) -> Iterable[Any]:
        found = alg.jaccard_coefficient(library.snapshot, [(library.id(G, u), library.id(G, v)) for u, v in pairs])
        alone = [not any(G.lists.neighbor_places(G.place(node)) for node in pair) for pair in pairs]
        return [0 if none else score for none, (_, _, score) in zip(alone, found, strict=True)]

    return _predicted(G, ebunch, scores)


@offer(ebunch=_twice)
def preferential_attachment(G: Graph, ebunch: Any = None) -> Iterator[tuple[Any, Any, Any]]:
    degrees = G.lists.degrees()
    return _predicted(G, ebunch, lambda _, pairs: [degrees[G.place(u)] * degrees[G.place(v)] for u, v in pairs])


@offer(few="nodelist")
def triadic_census(G: Graph, nodelist: Any = None) -> dict[str, int]:
    if nodelist is not None or G.is_multigraph():
        raise NotImplementedError("the library counts the triads of all nodes of a simple graph")
    from networkx.algorithms.triads import TRIAD_NAMES

    census = alg.triadic_census(G.library().snapshot)
    return {name: census[name] for name in TRIAD_NAMES}


@offer()
def overall_reciprocity(G: Graph) -> float:
    if G.lists.entry_count == 0:
        raise nx.NetworkXError("Not defined for empty graphs")
    # NetworkX counts the edges that become one without directions. Parallel ones do if they have the same key.
    keys = G.edge_keys() if G.is_multigraph() else None
    count = 0
    without = set()
    for u, v, first, parallel in G.lists.edges():
        count += parallel
        for place in range(first, first + parallel):
            without.add((min(u, v), max(u, v), None if keys is None else keys[place]))
    return (count - len(without)) * 2 / count


@offer(few="nodes")
def reciprocity(G: Graph, nodes: Any = None) -> Any:
    if nodes is None:
        return overall_reciprocity(G)
    if not G.is_directed():
        raise NotImplementedError("NetworkX looks for predecessors, which only a directed graph has")

    def share(place: int) -> float | None:
        successors = set(G.lists.neighbor_places(place))
        predecessors = set(G.lists.neighbor_places(place, True))
        count = len(successors) + len(predecessors)
        return 2 * len(successors & predecessors) / count if count else None

    if nodes in G:
        value = share(G.place(nodes))
        if value is None:
            raise nx.NetworkXError("Not defined for isolated nodes.")
        return value
    return {G.nodes[place]: share(place) for place in G.bunch(nodes)}


@offer(normalized=lambda value: "random graphs scale the result" if value else "")
def rich_club_coefficient(
    G: Graph, normalized: Any = True, Q: Any = 100, seed: Any = None, *, n_samples: Any = 1
) -> dict[int, float]:
    if G.loop_count():
        raise Exception("rich_club_coefficient is not implemented for graphs with self loops.")
    return alg.rich_club_coefficient(G.library().snapshot)


# --- structural holes ---------------------------------------------------------------------------------

# NetworkX has two methods, one for all nodes at once, which it takes if SciPy is installed. Where they differ, there is
# no result to give.


def _holes(G: Graph, nodes: Any, weight: Any, function: Callable[..., dict[str, float]]) -> dict[Any, float]:
    if nodes is not None:
        raise NotImplementedError("NetworkX has another method for some nodes")
    if G.is_multigraph() or G.loop_count():
        raise NotImplementedError("the library has the measure for simple graphs without self-loops")
    if len(G) == 0:
        raise NotImplementedError("NetworkX has two methods, whose results differ for a graph without nodes")
    if weight is not None:
        costs = G.costs(weight)
        if not costs.exact or costs.zero:
            raise NotImplementedError("the weights must be greater than 0 and exact as floats")
    library = G.library(weight)
    return library.dict(function(library.snapshot, weighted=library.weighted))


@offer(weight=attribute)
def constraint(G: Graph, nodes: Any = None, weight: Any = None) -> dict[Any, float]:
    if G.is_directed():
        out, inc = G.lists.degrees(None, "out"), G.lists.degrees(None, "in")
        if any(a == 0 and b > 0 for a, b in zip(out, inc, strict=True)):
            raise NotImplementedError("NetworkX has two methods, whose results differ for nodes without successors")
    return _holes(G, nodes, weight, alg.constraint)


@offer(weight=attribute)
def effective_size(G: Graph, nodes: Any = None, weight: Any = None) -> dict[Any, float]:
    if G.is_directed() or weight is not None:
        raise NotImplementedError("NetworkX has two methods, whose results differ for directed or weighted graphs")
    return _holes(G, nodes, weight, alg.effective_size)


@offer(weight=attribute)
def local_constraint(G: Graph, u: Any, v: Any, weight: Any = None) -> float:
    G.neighbor_place(u)
    if v not in G or G.is_multigraph() or G.loop_count():
        raise NotImplementedError("the library has the measure for two nodes of a simple graph without self-loops")
    if weight is not None and (G.costs(weight).zero or not G.costs(weight).exact):
        raise NotImplementedError("the weights must be greater than 0 and exact as floats")
    place = G.place(u)
    if not G.lists.neighbor_places(place) and not G.lists.neighbor_places(place, True):
        return 0
    library = G.library(weight)
    return alg.local_constraint(library.snapshot, library.id(G, u), library.id(G, v), weighted=library.weighted)


# --- the nearest center -------------------------------------------------------------------------------


@offer(weight=attribute)
def voronoi_cells(G: Graph, center_nodes: Any, weight: Any = "weight") -> dict[Any, set[Any]]:
    if not center_nodes:
        raise ValueError("sources must not be empty")
    for node in center_nodes:
        if node not in G:
            raise nx.NodeNotFound(f"Node {node} not found in graph")
    costs = G.costs(weight)
    if costs.negative:
        raise NotImplementedError("shortest paths with negative weights lead nowhere")
    nearest = G.lists.origins(costs, [G.place(node) for node in center_nodes])
    cells: dict[Any, set[Any]] = {}
    for node, center in nearest.items():
        cells.setdefault(center, set()).add(node)
    unreachable = set(G) - nearest.keys()
    if unreachable:
        cells["unreachable"] = unreachable
    return cells


# --- hashes -------------------------------------------------------------------------------------------

_HASHES = "The hashes produced for {} due to a bugfix {}(see documentation)."


def _refined(
    G: Graph, edge_attr: Any, node_attr: Any, iterations: Any, function: Callable[..., Any], version: str, **more: Any
) -> Any:
    if edge_attr is not None:
        raise NotImplementedError("the attributes of edges are text in NetworkX")
    if G.is_directed():
        track = "to track in and out edges separately " if "3.5" in version and "version" in version else ""
        warnings.warn(_HASHES.format(f"directed graphs changed in {version}", track), UserWarning, stacklevel=4)
    if iterations <= 0:
        raise ValueError("The WL algorithm requires that `iterations` be positive")
    library = G.library()
    labels = None
    if node_attr:
        values = G.values(node_attr)
        for value in values:
            if value is MISSING:
                raise KeyError(node_attr)
        labels = {library.id(G, node): str(value) for node, value in zip(G, values, strict=True)}
        if not all(label.isascii() for label in labels.values()):
            raise NotImplementedError("NetworkX stops at a label that is not ASCII")
    else:
        warnings.warn(
            _HASHES.format("graphs without node or edge attributes changed in v3.5", ""), UserWarning, stacklevel=4
        )
    return library, function(library.snapshot, iterations=iterations, node_labels=labels, **more)


@offer()
def weisfeiler_lehman_graph_hash(
    G: Graph, edge_attr: Any = None, node_attr: Any = None, iterations: Any = 3, digest_size: Any = 16
) -> str:
    _, digest = _refined(
        G, edge_attr, node_attr, iterations, alg.weisfeiler_lehman_graph_hash, "version v3.5", digest_size=digest_size
    )
    return str(digest)


@offer()
def weisfeiler_lehman_subgraph_hashes(
    G: Graph,
    edge_attr: Any = None,
    node_attr: Any = None,
    iterations: Any = 3,
    digest_size: Any = 16,
    include_initial_labels: Any = False,
) -> dict[Any, list[str]]:
    library, digests = _refined(
        G,
        edge_attr,
        node_attr,
        iterations,
        alg.weisfeiler_lehman_subgraph_hashes,
        "v3.5",
        digest_size=digest_size,
        include_initial_labels=bool(include_initial_labels),
    )
    result: dict[Any, list[str]] = library.dict(digests)
    return result


# --- similar nodes ------------------------------------------------------------------------------------


@offer(graph=unweighted)
def simrank_similarity(
    G: Graph,
    source: Any = None,
    target: Any = None,
    importance_factor: Any = 0.9,
    max_iterations: Any = 1000,
    tolerance: Any = 0.0001,
) -> Any:
    for role, node in (("Source", source), ("Target", target)):
        if node is not None and node not in G:
            raise nx.NodeNotFound(f"{role} node {node} not in G")
    if max_iterations < 1:
        raise NotImplementedError("NetworkX has no error for a search without iterations")
    library = _own_weights(G)
    # (For NetworkX, the last round never settles. ``numpy.allclose`` says when another one does.)
    rows = _simrank_similarity(
        library.snapshot,
        float(importance_factor),
        max_iterations - 1,
        absolute=float(tolerance),
        relative=1e-05,
        weighted=library.weighted,
    )
    if rows is None or max_iterations == 1:
        raise nx.ExceededMaxIterations(f"simrank did not converge after {max_iterations} iterations.")
    if source is None:
        # (Then, NetworkX has all pairs, whatever the target is.)
        return {node: dict(zip(G, row, strict=True)) for node, row in zip(G, rows, strict=True)}
    row = rows[G.place(source)]
    return dict(zip(G, row, strict=True)) if target is None else row[G.place(target)]


def _own_weights(G: Graph) -> Library:
    """The graph with the weights that a function reads without saying so: those of a version, and those that NetworkX
    adds up for parallel edges. (Another graph that has any is refused before.)"""
    if not isinstance(G, Version):
        return G.library(total=True)
    if not G.costs("weight").exact:
        raise NotImplementedError(_INEXACT)
    return G.library("weight", total=True)


# --- communities --------------------------------------------------------------------------------------


@offer(cliques=lambda value: "" if value is None else "the library finds the cliques itself")
def k_clique_communities(G: Graph, k: Any, cliques: Any = None) -> Iterator[frozenset[Any]]:
    def communities() -> Iterator[frozenset[Any]]:
        if k < 2:
            raise nx.NetworkXError(f"k={k}, k must be greater than 1.")
        if G.is_directed():
            raise nx.NetworkXNotImplemented("not implemented for directed type")
        library = G.library()
        for community in alg.k_clique_communities(library.snapshot, k):
            yield frozenset(library.nodes(community))

    return communities()


@offer()
def label_propagation_communities(G: Graph) -> Any:
    if G.is_multigraph() or G.loop_count():
        raise NotImplementedError("parallel edges and self-loops count for the degrees that decide who comes first")
    library = G.library()
    parts = [library.nodes(part) for part in alg.label_propagation_communities(library.snapshot)]
    # NetworkX has them in the order of their first nodes.
    first = {min(G.place(node) for node in part): set(part) for part in parts}
    return dict(sorted(first.items())).values()


def _strategy(value: Any) -> str:
    return "" if value == "largest_first" else "the strategy goes by the order of sets"


@offer(strategy=_strategy, interchange=lambda value: "the library does not interchange colors" if value else "")
def greedy_color(G: Graph, strategy: Any = "largest_first", interchange: Any = False) -> dict[Any, int]:
    if len(G) == 0:
        return {}
    library = G.library()
    if G.is_directed():
        raise NotImplementedError("the library colors undirected graphs")
    degrees = G.lists.degrees()
    if G.is_multigraph():
        raise NotImplementedError("parallel edges count for the degrees that decide who comes first")
    colors = library.dict(alg.greedy_color(library.snapshot))
    order = sorted(range(len(G)), key=degrees.__getitem__, reverse=True)
    return {G.nodes[place]: colors[G.nodes[place]] for place in order}


# --- classes of nodes ---------------------------------------------------------------------------------


def _classes(G: Graph, label_name: Any, function: Callable[..., dict[str, Any]], **more: Any) -> list[Any]:
    if len(G) == 0:
        raise nx.NetworkXError("Graph has no nodes or edges")
    given = {node: value for node, value in zip(G, G.values(label_name), strict=True) if value is not MISSING}
    if not given:
        raise nx.NetworkXError(f"No node on the input graph is labeled by '{label_name}'.")
    if len({type(value) for value in given.values()}) > 1 or type(next(iter(given.values()))) not in (int, str, float):
        raise NotImplementedError("the labels must be of one type, int, float or str")
    library = _own_weights(G)
    labels = {library.id(G, node): value for node, value in given.items()}
    found = function(library.snapshot, labels, weighted=library.weighted, **more)
    return list(found.values())


@offer(graph=unweighted)
def harmonic_function(G: Graph, max_iter: Any = 30, label_name: Any = "label") -> list[Any]:
    return _classes(G, label_name, alg.harmonic_function, max_iter=max_iter)


@offer(graph=unweighted)
def local_and_global_consistency(
    G: Graph, alpha: Any = 0.99, max_iter: Any = 30, label_name: Any = "label"
) -> list[Any]:
    return _classes(G, label_name, alg.local_and_global_consistency, alpha=alpha, max_iter=max_iter)
