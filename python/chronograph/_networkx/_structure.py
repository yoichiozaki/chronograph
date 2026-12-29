"""What a graph is made of: triangles, cores, trees, sides, matchings, and whether it is of some kind."""

from __future__ import annotations

from collections import Counter
from collections.abc import Iterator
from typing import Any

import networkx as nx

from chronograph import algorithms as alg
from chronograph._native import _square_clustering
from chronograph._networkx._graph import Graph
from chronograph._networkx._offer import VERSION, absent, attribute, offer, undirected_simple

_LOOPS = "Consider using G.remove_edges_from(nx.selfloop_edges(G))."


def _simple(G: Graph) -> None:
    if G.is_multigraph():
        raise nx.NetworkXNotImplemented("not implemented for multigraph type")


def _only(G: Graph, nodes: Any, values: dict[Any, Any]) -> Any:
    """The values of the nodes that NetworkX takes for ``nodes``: that of one node, or a dict."""
    if nodes in G:
        return values[nodes]
    return values if nodes is None else {G.nodes[place]: values[G.nodes[place]] for place in G.bunch(nodes)}


# --- triangles ----------------------------------------------------------------------------------------


@offer(few="nodes")
def triangles(G: Graph, nodes: Any = None) -> Any:
    if nodes is not None:
        _simple(G)
    library = G.library()
    return _only(G, nodes, library.dict(alg.triangles(library.snapshot)))


def _strengths(G: Graph, weight: Any) -> tuple[Any, bool]:
    """The graph for a function of the library that calculates with weights as floats, and whether it has any."""
    if weight is not None and not G.costs(weight).exact:
        raise NotImplementedError("the function calculates with floats, which do not hold every weight beyond 2**53")
    library = G.library(weight)
    return library, library.weighted


@offer(weight=attribute, few="nodes")
def clustering(G: Graph, nodes: Any = None, weight: Any = None) -> Any:
    _simple(G)
    library, weighted = _strengths(G, weight)
    if weighted and G.loop_count():
        raise NotImplementedError("the greatest weight can be that of a self-loop")
    if weighted and G.costs(weight).zero and not any(G.lists.degrees(G.costs(weight))):
        raise NotImplementedError("NetworkX divides by the greatest weight, which is 0")
    values = library.dict(alg.clustering(library.snapshot, weighted=weighted))
    # (Where there are no triangles, NetworkX has the integer 0.)
    return _only(G, nodes, {node: value or 0 for node, value in values.items()})


@offer(weight=attribute, few="nodes")
def average_clustering(G: Graph, nodes: Any = None, weight: Any = None, count_zeros: Any = True) -> float:
    values = clustering(G, nodes, weight)
    if nodes in G:
        # The value of one node has no values.
        return values.values()  # type: ignore[no-any-return]
    counted = list(values.values()) if count_zeros else [value for value in values.values() if abs(value) > 0]
    return float(sum(counted) / len(counted))


@offer()
def transitivity(G: Graph) -> Any:
    if G.is_directed():
        raise NotImplementedError("NetworkX looks at the outgoing edges of a directed graph")
    _simple(G)
    return alg.transitivity(G.library().snapshot) or 0


@offer(few="nodes")
def square_clustering(G: Graph, nodes: Any = None) -> Any:
    if G.is_directed():
        raise NotImplementedError("NetworkX looks at the outgoing edges of a directed graph")
    # (Where no square is possible, NetworkX has the integer 0.)
    values = _square_clustering(G.library().snapshot)
    return _only(G, nodes, {node: 0 if value is None else value for node, value in zip(G, values, strict=True)})


@offer(few="nodes")
def generalized_degree(G: Graph, nodes: Any = None) -> Any:
    _simple(G)
    library = G.library()
    values = library.dict(alg.generalized_degree(library.snapshot))
    return _only(G, nodes, {node: Counter(own) for node, own in values.items()})


# --- cores --------------------------------------------------------------------------------------------


@offer()
def core_number(G: Graph) -> dict[Any, int]:
    if G.loop_count():
        raise nx.NetworkXNotImplemented(f"Input graph has self loops which is not permitted; {_LOOPS}")
    if G.is_directed():
        raise NotImplementedError("the cores of a directed graph count both directions")
    library = G.library()
    return library.dict(alg.core_number(library.snapshot))


@offer()
def onion_layers(G: Graph) -> dict[Any, int]:
    if G.loop_count():
        raise nx.NetworkXNotImplemented(f"Input graph contains self loops which is not permitted; {_LOOPS}")
    library = G.library()
    layers = list(alg.onion_layers(library.snapshot).values())
    # NetworkX goes through the layers, and in each through the nodes by the degree that is left to them.
    left = [0] * len(G)
    for u, v, _, _ in G.lists.edges():
        left[u] += layers[v] >= layers[u]
        left[v] += layers[u] >= layers[v]
    order = sorted(range(len(G)), key=lambda place: (layers[place], left[place]))
    return {G.nodes[place]: layers[place] for place in order}


# --- degrees ------------------------------------------------------------------------------------------


@offer()
def isolates(G: Graph) -> Iterator[Any]:
    return (node for node, degree in zip(G, G.lists.degrees(), strict=True) if degree == 0)


@offer()
def number_of_isolates(G: Graph) -> int:
    return G.lists.degrees().count(0)


@offer()
def is_isolate(G: Graph, n: Any) -> bool:
    if n not in G:
        # The degrees of some nodes, which are not 0.
        G.bunch(n)
        return False
    place = G.place(n)
    return not G.lists.neighbor_places(place) and not G.lists.neighbor_places(place, True)


@offer()
def number_of_selfloops(G: Graph) -> int:
    return G.loop_count()


@offer()
def is_empty(G: Graph) -> bool:
    return G.lists.entry_count == 0


@offer()
def is_regular(G: Graph) -> bool:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Graph has no nodes.")
    directions = ("in", "out") if G.is_directed() else ("both",)
    return all(len(set(G.lists.degrees(None, direction))) == 1 for direction in directions)


@offer()
def is_k_regular(G: Graph, k: Any) -> bool:
    return all(degree == k for degree in G.lists.degrees())


# --- trees --------------------------------------------------------------------------------------------


def _nodes(G: Graph) -> None:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("G has no nodes.")


@offer()
def is_tree(G: Graph) -> bool:
    _nodes(G)
    return len(G) - 1 == G.edge_count() and G.lists.component_size(0) == len(G)


@offer()
def is_forest(G: Graph) -> bool:
    _nodes(G)
    # A component has at least one edge less than nodes, so no other one makes up for one with more.
    return len(G) - G.lists.component_count() == G.edge_count()


@offer()
def is_arborescence(G: Graph) -> bool:
    return is_tree(G) and max(G.lists.degrees(None, "in")) <= 1


@offer()
def is_branching(G: Graph) -> bool:
    return is_forest(G) and max(G.lists.degrees(None, "in")) <= 1


def _spanning(algorithm: Any) -> str:
    if algorithm in ("prim", "boruvka", "borůvka"):
        return f"the method {algorithm} takes edges in the order of a set"
    return ""


def _spanning_edges(
    G: Graph, maximum: bool, algorithm: Any, weight: Any, keys: Any, data: Any
) -> Iterator[tuple[Any, ...]]:
    if algorithm != "kruskal":
        raise ValueError(f"{algorithm} is not a valid choice for an algorithm.")
    chosen = G.lists.kruskal(G.costs(weight), maximum=maximum)
    names = G.edge_keys() if G.is_multigraph() and keys else None
    attributes = G.edge_data() if data else None
    nodes = G.nodes

    def edges() -> Iterator[tuple[Any, ...]]:
        for u, v, place in chosen:
            edge: tuple[Any, ...] = (nodes[u], nodes[v])
            if names is not None:
                edge = (*edge, names[place])
            yield edge if attributes is None else (*edge, attributes[place])

    return edges()


@offer(weight=attribute, algorithm=_spanning)
def minimum_spanning_edges(
    G: Graph,
    algorithm: Any = "kruskal",
    weight: Any = "weight",
    keys: Any = True,
    data: Any = True,
    ignore_nan: Any = False,
) -> Iterator[tuple[Any, ...]]:
    return _spanning_edges(G, False, algorithm, weight, keys, data)


@offer(weight=attribute, algorithm=_spanning)
def maximum_spanning_edges(
    G: Graph,
    algorithm: Any = "kruskal",
    weight: Any = "weight",
    keys: Any = True,
    data: Any = True,
    ignore_nan: Any = False,
) -> Iterator[tuple[Any, ...]]:
    return _spanning_edges(G, True, algorithm, weight, keys, data)


def _spanning_tree(G: Graph, maximum: bool, weight: Any, algorithm: Any) -> Any:
    _undirected(G)
    edges = _spanning_edges(G, maximum, algorithm, weight, True, True)
    tree = G.empty_graph()
    tree.add_nodes_from(zip(G, G.node_data(), strict=True))
    tree.add_edges_from(edges)
    return tree


def _undirected(G: Graph) -> None:
    if G.is_directed():
        raise nx.NetworkXNotImplemented("not implemented for directed type")


@offer(weight=attribute, algorithm=_spanning)
def minimum_spanning_tree(G: Graph, weight: Any = "weight", algorithm: Any = "kruskal", ignore_nan: Any = False) -> Any:
    return _spanning_tree(G, False, weight, algorithm)


@offer(weight=attribute, algorithm=_spanning)
def maximum_spanning_tree(G: Graph, weight: Any = "weight", algorithm: Any = "kruskal", ignore_nan: Any = False) -> Any:
    return _spanning_tree(G, True, weight, algorithm)


@offer(weight=attribute)
def number_of_spanning_trees(G: Graph, *, root: Any = None, weight: Any = None) -> Any:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Graph G must contain at least one node.")
    if G.is_directed():
        if root is None:
            raise nx.NetworkXError("Input `root` must be provided when G is directed")
        if root not in G:
            raise nx.NetworkXError("The node root is not in the graph G.")
    if G.lists.component_count() != 1:
        return 0
    if weight is not None and not G.costs(weight).exact:
        raise NotImplementedError("the function calculates with floats, which do not hold every weight beyond 2**53")
    library = G.library(weight, total=True)
    start = library.id(G, root) if G.is_directed() else None
    return alg.number_of_spanning_trees(library.snapshot, root=start, weighted=library.weighted)


# --- Euler --------------------------------------------------------------------------------------------


def _balance(G: Graph) -> list[int]:
    """How many more edges leave each node of a directed graph than enter it."""
    return [out - inc for out, inc in zip(G.lists.degrees(None, "out"), G.lists.degrees(None, "in"), strict=True)]


def _connected(G: Graph, strongly: bool = False) -> bool:
    if len(G) == 0:
        raise nx.NetworkXPointlessConcept("Connectivity is undefined for the null graph.")
    return len(G.lists.strong_components()) == 1 if strongly else G.lists.component_size(0) == len(G)


def eulerian(G: Graph) -> bool:
    if G.is_directed():
        return not any(_balance(G)) and _connected(G, strongly=True)
    return all(degree % 2 == 0 for degree in G.lists.degrees()) and _connected(G)


@offer()
def is_eulerian(G: Graph) -> bool:
    return eulerian(G)


@offer()
def has_eulerian_path(G: Graph, source: Any = None) -> bool:
    if is_eulerian(G):
        return True
    if G.is_directed():
        balance = _balance(G)
        if source is not None and balance[G.place(source)] != 1:
            return False
        if any(abs(own) > 1 for own in balance) or balance.count(1) > 1 or balance.count(-1) > 1:
            return False
        return _connected(G)
    degrees = G.lists.degrees()
    if source is not None and degrees[G.place(source)] % 2 != 1:
        return False
    return sum(degree % 2 for degree in degrees) == 2 and _connected(G)


@offer()
def is_semieulerian(G: Graph) -> bool:
    return has_eulerian_path(G) and not is_eulerian(G)


# --- two sides ----------------------------------------------------------------------------------------


@offer("color")
def bipartite_color(G: Graph) -> dict[Any, int]:
    sides = G.lists.two_sides()
    if sides is None:
        raise nx.NetworkXError("Graph is not bipartite.")
    return sides


@offer()
def is_bipartite(G: Graph) -> bool:
    return G.lists.two_sides() is not None


@offer("sets")
def bipartite_sets(G: Graph, top_nodes: Any = None) -> tuple[set[Any], set[Any]]:
    if top_nodes is not None:
        top = set(top_nodes)
        return top, set(G) - top
    if not _connected(G):
        raise nx.AmbiguousSolution("Disconnected graph: Ambiguous solution for bipartite sets.")
    sides = bipartite_color(G)
    return {node for node, side in sides.items() if side}, {node for node, side in sides.items() if not side}


@offer()
def is_bipartite_node_set(G: Graph, nodes: Any) -> bool:
    given = set(nodes)
    if len(given) < len(nodes):
        raise nx.AmbiguousSolution(
            "The input node set contains duplicates.\n"
            "This may lead to incorrect results when using it in bipartite algorithms.\n"
            "Consider using set(nodes) as the input"
        )
    _undirected(G)
    sides = G.lists.two_sides()
    if sides is None:
        raise NotImplementedError("NetworkX looks at one component after the other")
    # In every component, the nodes of one side are given and those of the other are not.
    return all(len({(sides[node] == 1) == (node in given) for node in part}) == 1 for part in G.lists.components())


@offer("density")
def bipartite_density(B: Graph, nodes: Any) -> float:
    m = B.edge_count()
    inner = len(nodes)
    pairs = inner * (len(B) - inner)
    if m == 0:
        return 0.0
    return m / (2 * pairs) if B.is_directed() else m / pairs


# --- matchings ----------------------------------------------------------------------------------------


@offer()
def maximal_matching(G: Graph) -> set[tuple[Any, Any]]:
    return set(G.lists.maximal_matching())


def _matched(G: Graph, matching: Any) -> set[Any] | None:
    """The nodes of a matching, None if it is none."""
    if isinstance(matching, dict):
        edges: set[tuple[Any, Any]] = set()
        for u, v in matching.items():
            if (v, u) in edges or (u, v) in edges:
                continue
            if u == v:
                raise nx.NetworkXError(f"Selfloops cannot appear in matchings {(u, v)}")
            edges.add((u, v))
        matching = edges
    nodes: set[Any] = set()
    for edge in matching:
        if len(edge) != 2:
            raise nx.NetworkXError(f"matching has non-2-tuple edge {edge}")
        u, v = edge
        if u not in G or v not in G:
            raise nx.NetworkXError(f"matching contains edge {edge} with node not in G")
        if u == v or not G.lists.has_edge(G.place(u), G.place(v)) or u in nodes or v in nodes:
            return None
        nodes.update(edge)
    return nodes


@offer()
def is_matching(G: Graph, matching: Any) -> bool:
    return _matched(G, matching) is not None


@offer()
def is_maximal_matching(G: Graph, matching: Any) -> bool:
    if G.is_multigraph():
        raise NotImplementedError("NetworkX stops at the keys of parallel edges")
    matched = _matched(G, matching)
    if matched is None:
        return False
    free = [node not in matched for node in G]
    return not any(free[u] and free[v] and u != v for u, v, _, _ in G.lists.edges())


@offer()
def is_perfect_matching(G: Graph, matching: Any) -> bool:
    matched = _matched(G, matching)
    return matched is not None and len(matched) == len(G)


# --- of some kind -------------------------------------------------------------------------------------


@offer()
def is_planar(G: Graph) -> bool:
    if G.is_directed():
        raise NotImplementedError("the library takes undirected graphs")
    return alg.is_planar(G.library().snapshot)


@offer()
def is_chordal(G: Graph) -> bool:
    if len(G) <= 3:
        return True
    if G.loop_count():
        raise NotImplementedError("NetworkX stops at some self-loops")
    return alg.is_chordal(G.library().snapshot)


@offer()
def chordal_graph_treewidth(G: Graph) -> int:
    undirected_simple(G)
    if len(G) == 0 or G.loop_count():
        raise NotImplementedError("NetworkX stops at a graph without nodes and at some self-loops")
    if not alg.is_chordal(G.library().snapshot):
        raise nx.NetworkXError("Input graph is not chordal.")
    return alg.chordal_graph_treewidth(G.library().snapshot)


@offer()
def is_dominating_set(G: Graph, nbunch: Any) -> bool:
    given = {node for node in nbunch if node in G}
    reached = {node for own in given for node in G.lists.neighbors(G.place(own))}
    return len(given | reached) == len(G)


@offer()
def is_tournament(G: Graph) -> bool:
    n = len(G)
    edges = G.lists.edges()
    pairs = {(u, v) if u < v else (v, u) for u, v, _, _ in edges if u != v}
    return len(edges) == len(pairs) == n * (n - 1) // 2


def _reachable(G: Graph) -> dict[Any, int]:
    """The number of the strongly connected component of each node. In a tournament, all nodes of one lead to all of
    those with lower numbers."""
    if not is_tournament(G):
        raise NotImplementedError("the graph is no tournament")
    parts = G.lists.strong_components()
    return {G.nodes[place]: number for number, part in enumerate(parts) for place in part}


@offer()
def is_reachable(G: Graph, s: Any, t: Any) -> bool:
    if s not in G or t not in G:
        raise NotImplementedError("NetworkX has no error for something that is no node")
    number = _reachable(G)
    return number[s] >= number[t]


@offer("tournament_is_strongly_connected")
def tournament_is_strongly_connected(G: Graph) -> bool:
    return max(_reachable(G).values(), default=0) == 0


@offer()
def score_sequence(G: Graph) -> list[int]:
    return sorted(G.lists.degrees(None, "out"))


@offer()
def girth(G: Graph) -> Any:
    if G.loop_count():
        return 1
    found = alg.girth(G.library().snapshot)
    return float("inf") if found is None else found


@offer(
    graphs=2,
    node_match=absent("nodes can only be compared in Python"),
    edge_match=absent("edges can only be compared in Python"),
)
def is_isomorphic(G1: Graph, G2: Graph, node_match: Any = None, edge_match: Any = None) -> bool:
    if G1.is_directed() != G2.is_directed():
        raise nx.NetworkXError("Graphs G1 and G2 are not of the same type.")
    return _isomorphic(G1, G2)


def _isomorphic(G1: Graph, G2: Graph) -> bool:
    if G1.is_multigraph() or G2.is_multigraph():
        # As many parallel edges as weights.
        a, b = G1.library(total=True), G2.library(total=True)
        return alg.is_isomorphic(a.snapshot, b.snapshot, weighted=True)
    return alg.is_isomorphic(G1.library().snapshot, G2.library().snapshot)


_label = absent("nodes can only be compared in Python")


def _same(FG: Graph, SG: Graph) -> bool:
    if len(FG) == 0 or len(SG) == 0:
        return False
    if FG.is_directed() != SG.is_directed():
        if VERSION < (3, 7):
            raise NotImplementedError("NetworkX has no error for a directed graph beside an undirected one")
        raise nx.NetworkXError("SG and FG must have the same directedness")
    return _isomorphic(FG, SG)


# (The names of the graphs have changed.)
if VERSION >= (3, 7):

    @offer(graphs=2, node_label=_label)
    def vf2pp_is_isomorphic(FG: Graph, SG: Graph, node_label: Any = None, default_label: Any = None) -> bool:
        return _same(FG, SG)

else:

    @offer(graphs=2, node_label=_label)
    def vf2pp_is_isomorphic(  # type: ignore[misc]
        G1: Graph, G2: Graph, node_label: Any = None, default_label: Any = None
    ) -> bool:
        return _same(G1, G2)


def _traits(G: Graph, properties: str) -> Iterator[list[tuple[int, ...]]]:
    """For more and more of the properties what every node has, sorted."""
    columns: list[list[int]] = []
    for name in "dtc":
        if name not in properties:
            continue
        if name == "d":
            columns.append(G.lists.degrees())
        elif name == "t":
            columns.append(list(triangles(G).values()))
        else:
            columns.append(G.lists.clique_sizes()[1])
        yield sorted(zip(*columns, strict=True))


def _alike(G1: Graph, G2: Graph, properties: Any) -> bool:
    if len(G1) != len(G2):
        return False
    if G1.is_directed() or G2.is_directed():
        raise NotImplementedError("the backend has the triangles and cliques of undirected graphs")
    return all(a == b for a, b in zip(_traits(G1, properties), _traits(G2, properties), strict=True))


@offer(graphs=2)
def could_be_isomorphic(G1: Graph, G2: Graph, *, properties: Any = "dtc") -> bool:
    return _alike(G1, G2, properties)


@offer(graphs=2)
def fast_could_be_isomorphic(G1: Graph, G2: Graph) -> bool:
    return _alike(G1, G2, "dt")


@offer(graphs=2)
def faster_could_be_isomorphic(G1: Graph, G2: Graph) -> bool:
    return _alike(G1, G2, "d")
