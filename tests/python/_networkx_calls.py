"""Random graphs of NetworkX, and calls of its functions for them.

``CALLS`` has for every function that the backend offers what to call it with. The arguments include wrong ones: the
backend raises what NetworkX raises.
"""

from __future__ import annotations

import collections
import importlib
import inspect
import itertools
import math
import random
import re
import warnings
from collections.abc import Callable, Iterable, Iterator, Mapping
from dataclasses import dataclass, field
from fractions import Fraction
from functools import partial
from typing import Any

import networkx as nx

Call = tuple[tuple[Any, ...], dict[str, Any]]

VERSION = tuple(map(int, nx.__version__.split(".")[:2]))
#: What is no node of any graph here.
NOWHERE = "nowhere"
#: How the weights of a graph can be: without any, some missing, whole, with 0, with floats, with both, negative, all 0.
WEIGHTS = ("none", "some", "whole", "zero", "float", "mixed", "negative", "nought")


def labels(rng: random.Random, count: int) -> list[Any]:
    """Some nodes in a random order: numbers, text, tuples and others, of one kind or mixed."""
    numbers: list[Any] = list(range(count))
    texts: list[Any] = [f"n{i}" for i in range(count)]
    pairs: list[Any] = [(i % 3, f"p{i}") for i in range(count)]
    others: list[Any] = [i + 0.5 if i % 2 else frozenset({i, "x"}) for i in range(count)]
    kind = rng.choice([numbers, numbers, texts, pairs, None])
    mixed = [rng.choice([numbers, texts, pairs, others])[i] for i in range(count)]
    out = list(mixed if kind is None else kind)
    rng.shuffle(out)
    return out


def weight(rng: random.Random, style: str) -> Any:
    whole, tenth = rng.randint(1, 5), rng.randint(1, 30) / 10
    if style == "nought":
        return 0
    if style == "zero":
        return rng.randint(0, 2)
    if style == "float":
        return tenth
    if style == "mixed":
        return rng.choice([whole, tenth])
    if style == "negative":
        return rng.choice([whole, whole, tenth, -1, -0.5])
    return whole


def graph(rng: random.Random, *, directed: bool, multigraph: bool = False, style: str = "none", nodes: int = 8) -> Any:
    """A random graph with a history: nodes and edges come in any order, and some are removed again."""
    G = {(False, False): nx.Graph, (True, False): nx.DiGraph, (False, True): nx.MultiGraph}.get(
        (directed, multigraph), nx.MultiDiGraph
    )()
    own = labels(rng, rng.choice([0, 1, 2, nodes, nodes, nodes, nodes - 1, nodes - 2]))
    density = rng.choice([0.15, 0.3, 0.3, 0.5, 0.9])
    for node in own:
        if rng.random() < 0.4:
            G.add_node(node)
    pairs = [(u, v) for u, v in itertools.product(own, own) if u != v or rng.random() < 0.2]
    pairs = [pair for pair in pairs if rng.random() < density / (1 if directed else 2)]
    if multigraph:
        pairs += rng.sample(pairs, len(pairs) // 3)
    rng.shuffle(pairs)
    for u, v in pairs:
        attributes: dict[str, Any] = {}
        if style != "none" and not (style == "some" and rng.random() < 0.5):
            attributes["weight"] = weight(rng, style)
        if style != "none":
            attributes["capacity"] = rng.randint(1, 9)
        G.add_edge(u, v, **attributes)
    G.add_nodes_from(own)
    for i, node in enumerate(own):
        G.nodes[node].update(kind=rng.choice("ab"), value=rng.randint(0, 4), odd=rng.randint(-1, 1), even=0)
        G.nodes[node].update(any=(True, 1, "x", 2.5)[i % 4], huge=i << 40, accent="\u00e9")
    if len(own) > 1 and rng.random() < 0.7:
        G.nodes[own[0]]["even"], G.nodes[own[1]]["even"] = -2, 2
    if len(own) > 3 and rng.random() < 0.3:
        G.remove_node(own[0])
    if G.number_of_edges() > 2 and rng.random() < 0.3:
        u, v = next(iter(G.edges()))
        G.remove_edge(u, v)
        G.add_edge(u, v)
    return G


def acyclic(rng: random.Random, G: Any) -> Any:
    """The part of a directed graph whose edges lead on in a random order of its nodes."""
    order = list(G)
    rng.shuffle(order)
    place = {node: i for i, node in enumerate(order)}
    kept = G.copy()
    edges = list(kept.edges(keys=True)) if kept.is_multigraph() else list(kept.edges())
    kept.remove_edges_from([edge for edge in edges if place[edge[0]] >= place[edge[1]]])
    return kept


def without_loops(G: Any) -> Any:
    H = G.copy()
    H.remove_edges_from(list(nx.selfloop_edges(H, keys=True) if H.is_multigraph() else nx.selfloop_edges(H)))
    return H


def largest(G: Any) -> Any:
    """The largest (weakly) connected component."""
    if len(G) == 0:
        return G
    parts = nx.weakly_connected_components(G) if G.is_directed() else nx.connected_components(G)
    return G.subgraph(max(parts, key=len)).copy()


def strong(rng: random.Random, G: Any, style: str) -> Any:
    """The graph with a way through all of its nodes, back to the first one."""
    H = G.copy()
    nodes = list(H)
    rng.shuffle(nodes)
    for u, v in itertools.pairwise([*nodes, *nodes[:1]]):
        if u != v and not H.has_edge(u, v):
            H.add_edge(u, v, **({} if style == "none" else {"weight": weight(rng, style), "capacity": 3}))
    return H


def tree(rng: random.Random, G: Any) -> Any:
    """The nodes of the graph with a few of its edges, which make a forest and now and then a tree."""
    H = G.copy()
    edges = list(H.edges(keys=True)) if H.is_multigraph() else list(H.edges())
    H.remove_edges_from(edges)
    parts = nx.utils.UnionFind(H)
    entered = set()
    for edge in edges:
        u, v = edge[:2]
        if parts[u] != parts[v] and v not in entered:
            parts.union(u, v)
            entered.add(v)
            H.add_edge(*edge, **G.edges[edge])
    return H


def two_sided(rng: random.Random, G: Any) -> Any:
    """The graph without the edges inside two groups of its nodes."""
    H = G.copy()
    side = {node: rng.random() < 0.5 for node in H}
    H.remove_edges_from(
        [edge for edge in (H.edges(keys=True) if H.is_multigraph() else H.edges()) if side[edge[0]] == side[edge[1]]]
    )
    return H


def tournament(rng: random.Random, G: Any) -> Any:
    """The graph with one edge between any two of its nodes."""
    H = without_loops(G)
    for u, v in itertools.combinations(list(H), 2):
        if not H.has_edge(u, v) and not H.has_edge(v, u):
            H.add_edge(*rng.choice([(u, v), (v, u)]))
        elif H.has_edge(u, v) and H.has_edge(v, u):
            H.remove_edge(u, v)
    return H


def chordal(rng: random.Random, G: Any) -> Any:
    H = without_loops(G)
    return H if H.is_directed() or H.is_multigraph() else nx.complete_to_chordal_graph(H)[0]


def shaped(rng: random.Random, G: Any, shape: str, style: str) -> Any:
    """The graph turned into one of some kind, so that a function has more to say than its error."""
    match shape:
        case "acyclic":
            return acyclic(rng, G) if G.is_directed() else G
        case "simple":
            return without_loops(G)
        case "connected":
            return largest(without_loops(G))
        case "strong":
            return strong(rng, without_loops(G), style)
        case "tree":
            return tree(rng, without_loops(G))
        case "bipartite":
            return two_sided(rng, without_loops(G))
        case "tournament":
            return tournament(rng, G)
        case "chordal":
            return chordal(rng, G)
        case "loop":
            H = G.copy()
            for node in list(H)[:1]:
                H.add_edge(node, node, weight=-1)
            return H
        case "loops":
            H = nx.create_empty_copy(G)
            H.add_edges_from((node, node, {"weight": weight(rng, style)}) for node in list(H)[:3])
            return H
        case "euler":
            H = nx.create_empty_copy(G)
            nodes = strong(rng, H, "none")
            return nx.eulerize(nodes) if not G.is_directed() and len(G) > 2 else nodes
    return G


#: What the graphs for some functions look like more often than others.
SHAPES: dict[str, tuple[str, ...]] = {
    "average_shortest_path_length": ("connected", "strong"),
    "barycenter": ("connected", "strong"),
    "center": ("connected", "strong"),
    "centroid": ("connected", "strong"),
    "chordal_graph_treewidth": ("chordal",),
    "clustering": ("simple",),
    "color": ("bipartite", "tree"),
    "communicability_betweenness_centrality": ("connected",),
    "conductance": ("simple",),
    "constraint": ("simple",),
    "core_number": ("simple",),
    "dag_longest_path": ("acyclic",),
    "dag_longest_path_length": ("acyclic",),
    "diameter": ("connected", "strong"),
    "eccentricity": ("connected", "strong"),
    "effective_size": ("simple",),
    "all_topological_sorts": ("acyclic",),
    "bipartite_betweenness_centrality": ("bipartite",),
    "bipartite_closeness_centrality": ("bipartite",),
    "bipartite_degree_centrality": ("bipartite",),
    "chordal_graph_cliques": ("chordal",),
    "effective_graph_resistance": ("connected",),
    "find_cycle": ("simple", "tree"),
    "find_negative_cycle": ("loop", "any"),
    "find_minimal_d_separator": ("acyclic",),
    "is_minimal_d_separator": ("acyclic",),
    "is_reachable": ("tournament",),
    "kemeny_constant": ("connected",),
    "laplacian_centrality": ("connected", "simple", "any", "loops"),
    "lexicographical_topological_sort": ("acyclic",),
    "local_constraint": ("simple",),
    "min_cost_flow_cost": ("simple", "strong"),
    "tournament_is_strongly_connected": ("tournament",),
    "tree_centroid": ("tree",),
    "girth": ("simple", "tree"),
    "has_eulerian_path": ("euler", "connected"),
    "is_arborescence": ("tree",),
    "is_attracting_component": ("strong",),
    "is_biconnected": ("connected", "strong"),
    "is_bipartite": ("bipartite", "tree"),
    "is_bipartite_node_set": ("bipartite", "tree"),
    "is_branching": ("tree",),
    "is_chordal": ("chordal",),
    "is_d_separator": ("acyclic",),
    "is_eulerian": ("euler",),
    "is_forest": ("tree",),
    "is_semieulerian": ("euler", "connected"),
    "is_strongly_connected": ("strong",),
    "is_tournament": ("tournament",),
    "is_tree": ("tree",),
    "label_propagation_communities": ("simple",),
    "local_efficiency": ("simple",),
    "node_connectivity": ("strong", "simple"),
    "onion_layers": ("simple",),
    "periphery": ("connected", "strong"),
    "radius": ("connected", "strong"),
    "resistance_distance": ("connected",),
    "rich_club_coefficient": ("simple",),
    "score_sequence": ("tournament",),
    "sets": ("bipartite", "tree"),
    "topological_generations": ("acyclic",),
    "topological_sort": ("acyclic",),
    "transitive_reduction": ("acyclic",),
    "wiener_index": ("connected", "strong"),
    "edge_connectivity": ("strong", "simple"),
    "eulerian_circuit": ("euler",),
    "eulerian_path": ("euler", "connected"),
}


@dataclass
class Case:
    """A graph, and random arguments for it."""

    G: Any
    rng: random.Random
    style: str = "none"

    def node(self) -> Any:
        """A node, or now and then something else."""
        nodes = list(self.G)
        return self.rng.choice(nodes) if nodes and self.rng.random() < 0.93 else NOWHERE

    def some(self, count: int = 3) -> list[Any]:
        """A few different nodes."""
        nodes = list(self.G)
        return self.rng.sample(nodes, min(len(nodes), self.rng.randint(0, count)))

    def bunch(self) -> Any:
        """What NetworkX takes for some nodes: None, one, a list, a set or an iterator, with others among them."""
        nodes = self.some(4)
        if self.rng.random() < 0.3:
            nodes.append(NOWHERE)
        return self.rng.choice([None, None, self.node(), nodes, set(nodes), [], [[]], tuple(nodes), 7.25])

    def split(self) -> list[Any]:
        """A partition, or now and then something like one."""
        nodes = list(self.G)
        self.rng.shuffle(nodes)
        parts: list[Any] = [set() for _ in range(self.rng.randint(1, 3))]
        for node in nodes:
            self.rng.choice(parts).add(node)
        kind = self.rng.random()
        if kind < 0.1 and nodes:
            parts[0].add(nodes[0])
        elif kind < 0.2 and nodes:
            for part in parts:
                part.discard(nodes[0])
        elif kind < 0.25:
            parts[0].add(NOWHERE)
        return [part for part in parts if part or kind > 0.9]

    def pairs(self, count: int = 4) -> list[tuple[Any, Any]]:
        """Some pairs of nodes."""
        nodes = [*self.G]
        found = [(self.rng.choice(nodes), self.rng.choice(nodes)) for _ in range(count)] if nodes else []
        # (A node with itself is an extra case.)
        kept = [pair for pair in found if pair[0] != pair[1] or self.rng.random() < 0.1]
        return kept if self.rng.random() < 0.9 else [*kept, (NOWHERE, NOWHERE)]

    def part(self) -> Any:
        """Some nodes, as a set, a list or a tuple."""
        nodes = self.some(5)
        if self.rng.random() < 0.1:
            nodes.append(NOWHERE)
        return self.rng.choice([nodes, set(nodes), tuple(nodes)])

    def matching(self) -> Any:
        """Edges without a common node, or something like them."""
        G, rng = self.G, self.rng
        edges: set[Any] = set()
        seen: set[Any] = set()
        for u, v in rng.sample(list(G.edges()), G.number_of_edges()):
            if u != v and not {u, v} & seen and rng.random() < 0.9:
                edges.add((u, v))
                seen |= {u, v}
        kind = rng.random()
        if kind < 0.1:
            edges |= set(self.pairs(2))
        if kind < 0.15:
            edges.add((NOWHERE, NOWHERE))
        if kind < 0.3:
            return {u: v for a, b in edges for u, v in ((a, b), (b, a))}
        return edges


#: Functions with very many results for a graph with more than a few edges.
MANY = frozenset({"all_topological_sorts", "all_simple_paths", "all_simple_edge_paths", "simple_cycles"})


#: Functions that have little to say without negative weights.
NEGATIVE = frozenset({"find_negative_cycle", "negative_edge_cycle"})


def cases(name: str, count: int) -> Iterator[Case]:
    """Graphs for a function, always the same ones."""
    for i in range(count):
        rng = random.Random(f"{name} {i}")
        style = "negative" if name in NEGATIVE and i % 2 else WEIGHTS[i % len(WEIGHTS)]
        size = 5 if name in MANY else 8
        G = graph(rng, directed=i % 5 in (2, 4), multigraph=i % 5 > 2, style=style, nodes=size)
        shape = "any"
        if name in SHAPES and rng.random() < 0.8:
            shape = rng.choice(SHAPES[name])
        elif rng.random() < 0.6:
            shape = rng.choice(["acyclic", "connected", "simple"])
        yield Case(shaped(rng, G, shape, style), rng, style)


class Once(list[Any]):
    """An argument that a call gets as an iterator."""


class Items:
    """An iterator that looks like any other one of them."""

    def __init__(self, items: Iterable[Any]):
        self._items = iter(items)

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Items)

    def __hash__(self) -> int:
        return 1

    def __iter__(self) -> Items:
        return self

    def __next__(self) -> Any:
        return next(self._items)

    def __repr__(self) -> str:
        return "<an iterator>"


#: Values for any argument, wrong ones for most. Each is made anew for every call.
STRANGE: dict[str, Callable[[Case], Any]] = {
    "None": lambda c: None,
    "True": lambda c: True,
    "0": lambda c: 0,
    "2.5": lambda c: 2.5,
    "nan": lambda c: math.nan,
    "-inf": lambda c: -math.inf,
    "2**70": lambda c: 2**70,
    "text": lambda c: "weight",
    "nothing": lambda c: [],
    "a node": lambda c: next(iter(c.G)),
    "nodes": lambda c: [*list(c.G)[:1], []],
    "a set": lambda c: set(list(c.G)[:2]),
    "a fraction": lambda c: Fraction(3, 2),
    "an iterator": lambda c: Items(list(c.G)[:2]),
    "a mapping": lambda c: dict.fromkeys(c.G, 1),
    "a function": lambda c: len,
}


def strange(name: str, kinds: int = 4) -> Iterator[tuple[Any, str, Callable[[], Call]]]:
    """Calls of a function in which one argument after the other is one of :data:`STRANGE`, for a small graph of so many
    of the four kinds. A call has to be made anew each time, because it can use up an iterator."""
    G = nx.Graph()
    # (0 and 1 are no nodes, so that nothing here is equal to a node without being one.)
    G.add_nodes_from(range(2, 7), kind="a", value=1, demand=0, label="b")
    G.add_weighted_edges_from([(2, 3, 2), (3, 4, 1), (2, 4, 4), (4, 5, 1), (5, 6, 2)])
    nx.set_edge_attributes(G, 3, "capacity")
    D = nx.DiGraph(list(G.edges(data=True)))
    D.add_nodes_from(G.nodes(data=True))
    graphs = [G, D, nx.MultiGraph(G), nx.MultiDiGraph(D)]
    own = nx.utils.backends._registered_algorithms[name].orig_func
    parameters = [p.name for p in inspect.signature(own).parameters.values() if p.kind is not p.VAR_KEYWORD]
    # (A call has its arguments from the second one on: the graph is the first.)
    for (place, parameter), kind in itertools.product(enumerate(parameters[1:]), range(kinds)):
        if parameter in ("G2", "FG", "SG"):
            continue
        case = Case(graphs[(place + len(name) + kind) % 4], random.Random(3), "whole")
        args, kwargs = next(iter(CALLS[name](case)), call())
        if "seed" in parameters:
            # Without a start, NetworkX draws other nodes each time.
            kwargs = {"seed": 1, **kwargs}
        for label, value in STRANGE.items():
            if label == "2**70" and "iter" in parameter:
                continue  # NetworkX goes through all of these rounds.
            yield case.G, f"{parameter} is {label}", partial(_with, case, args, kwargs, place, parameter, value)


def _with(case: Case, args: Any, kwargs: Any, place: int, name: str, value: Callable[[Case], Any]) -> Call:
    """A call with another value for one argument."""
    if place < len(args):
        return (*args[:place], value(case), *args[place + 1 :]), kwargs
    return args, {**kwargs, name: value(case)}


Calls = Callable[[Case], Iterable[Call]]


def call(*args: Any, **kwargs: Any) -> Call:
    return args, kwargs


LIMITS = (None, 0, 1, 2, 3, 2.5, -1, math.inf)
WEIGHT_ARGUMENTS: tuple[dict[str, Any], ...] = ({}, {"weight": "weight"}, {"weight": None}, {"weight": "capacity"})


def _limits(c: Case, name: str) -> list[dict[str, Any]]:
    return [{}] + [{name: limit} for limit in c.rng.sample(LIMITS, 3)]


def _weights(c: Case) -> list[dict[str, Any]]:
    return [{"weight": "weight"}, c.rng.choice(WEIGHT_ARGUMENTS)]


_METHODS = ("bellman-ford", "floyd-warshall", "floyd-warshall-numpy", "other")


def _ends(c: Case) -> bool:
    """Whether the A* method of NetworkX comes to an end: it can go around in a circle of negative weights."""
    return c.style != "negative" or (c.G.is_directed() and nx.is_directed_acyclic_graph(c.G))


CALLS: dict[str, Calls] = {
    # --- traversal
    "bfs_edges": lambda c: [
        call(c.node(), **limit, **c.rng.choice([{}, {"reverse": True}])) for limit in _limits(c, "depth_limit")
    ],
    "bfs_tree": lambda c: [
        call(c.node(), **limit, **c.rng.choice([{}, {"reverse": True}])) for limit in _limits(c, "depth_limit")
    ],
    "bfs_predecessors": lambda c: [call(c.node(), **limit) for limit in _limits(c, "depth_limit")],
    "bfs_successors": lambda c: [call(c.node(), **limit) for limit in _limits(c, "depth_limit")],
    "bfs_layers": lambda c: [call(c.node()), call(c.some()), call(set(c.some())), call([NOWHERE])],
    "bfs_labeled_edges": lambda c: [call(c.node()), call(c.some()), call([*c.some(), NOWHERE])],
    "descendants_at_distance": lambda c: [call(c.node(), d) for d in (0, 1, 2, 9, 1.5, -1)],
    "dfs_edges": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    "dfs_tree": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    "dfs_labeled_edges": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    "dfs_predecessors": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    "dfs_successors": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    "dfs_preorder_nodes": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    "dfs_postorder_nodes": lambda c: [call(), *(call(c.node(), **limit) for limit in _limits(c, "depth_limit"))],
    # --- paths with the fewest edges
    "single_source_shortest_path_length": lambda c: [call(c.node(), **limit) for limit in _limits(c, "cutoff")],
    "single_target_shortest_path_length": lambda c: [call(c.node(), **limit) for limit in _limits(c, "cutoff")],
    "all_pairs_shortest_path_length": lambda c: [call(**limit) for limit in _limits(c, "cutoff")],
    "bidirectional_shortest_path": lambda c: [call(c.node(), c.node()) for _ in range(4)],
    "single_source_shortest_path": lambda c: [call(c.node(), **limit) for limit in _limits(c, "cutoff")],
    "single_target_shortest_path": lambda c: [call(c.node(), **limit) for limit in _limits(c, "cutoff")],
    "all_pairs_shortest_path": lambda c: [call(**limit) for limit in _limits(c, "cutoff")],
    "predecessor": lambda c: (
        [
            call(c.node(), **limit, **c.rng.choice([{}, {"return_seen": True}, {"target": c.node()}]))
            for limit in _limits(c, "cutoff")
        ]
        + [call(c.node(), c.node(), None, True)]
    ),
    "has_path": lambda c: [call(c.node(), c.node()) for _ in range(4)],
    # --- Dijkstra
    "dijkstra_path": lambda c: [call(c.node(), c.node(), **w) for w in _weights(c)],
    "dijkstra_path_length": lambda c: [call(c.node(), c.node(), **w) for w in _weights(c)],
    "single_source_dijkstra_path": lambda c: [
        call(c.node(), **w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")
    ],
    "single_source_dijkstra_path_length": lambda c: [
        call(c.node(), **w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")
    ],
    "single_source_dijkstra": lambda c: [
        call(c.node(), **w, **limit, **c.rng.choice([{}, {"target": c.node()}]))
        for w in _weights(c)
        for limit in _limits(c, "cutoff")
    ],
    "multi_source_dijkstra_path": lambda c: [
        call(set(c.some()), **w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")
    ],
    "multi_source_dijkstra_path_length": lambda c: [
        call(c.some(), **w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")
    ],
    "multi_source_dijkstra": lambda c: (
        [
            call(c.some(), **w, **limit, **c.rng.choice([{}, {"target": c.node()}]))
            for w in _weights(c)
            for limit in _limits(c, "cutoff")
        ]
        + [call([NOWHERE])]
    ),
    "dijkstra_predecessor_and_distance": lambda c: [
        call(c.node(), **w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")
    ],
    "all_pairs_dijkstra": lambda c: [call(**w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")],
    "all_pairs_dijkstra_path": lambda c: [call(**w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")],
    "all_pairs_dijkstra_path_length": lambda c: [
        call(**w, **limit) for w in _weights(c) for limit in _limits(c, "cutoff")
    ],
    "bidirectional_dijkstra": lambda c: [call(c.node(), c.node(), **w) for w in _weights(c) for _ in range(3)],
    # --- Bellman-Ford and others
    "bellman_ford_predecessor_and_distance": lambda c: [
        call(c.node(), **w, **c.rng.choice([{}, {"heuristic": True}, {"target": c.node()}])) for w in _weights(c)
    ],
    "single_source_bellman_ford": lambda c: [
        call(c.node(), **w, **c.rng.choice([{}, {"target": c.node()}])) for w in _weights(c) for _ in range(2)
    ],
    "single_source_bellman_ford_path": lambda c: [call(c.node(), **w) for w in _weights(c)],
    "single_source_bellman_ford_path_length": lambda c: [call(c.node(), **w) for w in _weights(c)],
    "bellman_ford_path": lambda c: [call(c.node(), c.node(), **w) for w in _weights(c)],
    "bellman_ford_path_length": lambda c: [call(c.node(), c.node(), **w) for w in _weights(c)],
    "all_pairs_bellman_ford_path": lambda c: [call(**w) for w in _weights(c)],
    "all_pairs_bellman_ford_path_length": lambda c: [call(**w) for w in _weights(c)],
    "negative_edge_cycle": lambda c: [
        call(**w, **c.rng.choice([{}, {"heuristic": False}])) for w in _weights(c) for _ in range(2)
    ],
    "find_negative_cycle": lambda c: [call(node, **w) for node in (c.node(), *list(c.G)[:1]) for w in _weights(c)],
    "johnson": lambda c: [call(**w) for w in _weights(c)],
    "floyd_warshall": lambda c: [call(**w) for w in _weights(c)],
    "floyd_warshall_predecessor_and_distance": lambda c: [call(**w) for w in _weights(c)],
    "astar_path": lambda c: [
        call(c.node(), c.node(), c.rng.choice([None, lambda u, v: 0, lambda u, v: 0.05]), **w, **limit)
        for w in (_weights(c) if _ends(c) else ())
        for limit in ({}, {"cutoff": c.rng.randint(0, 9)})
    ],
    "astar_path_length": lambda c: [
        call(c.node(), c.node(), c.rng.choice([None, lambda u, v: 0, lambda u, v: 0.05]), **w, **limit)
        for w in (_weights(c) if _ends(c) else ())
        for limit in ({}, {"cutoff": c.rng.randint(0, 9)})
    ],
    "shortest_path": lambda c: [
        call(*ends, **w, **c.rng.choice([{}, {"method": "bellman-ford"}, {"method": "other"}]))
        for w in ({}, *_weights(c))
        for ends in ((), (c.node(),), (None, c.node()), (c.node(), c.node()))
    ],
    "shortest_path_length": lambda c: [
        call(*ends, **w, **c.rng.choice([{}, {"method": "bellman-ford"}, {"method": "other"}]))
        for w in ({}, *_weights(c))
        for ends in ((), (c.node(),), (None, c.node()), (c.node(), c.node()))
    ],
    "average_shortest_path_length": lambda c: [
        call(**w, **c.rng.choice([{}, *({"method": method} for method in _METHODS)])) for w in ({}, *_weights(c))
    ],
    # --- all paths
    "all_shortest_paths": lambda c: [
        call(c.node(), c.node(), **w, **c.rng.choice([{}, {"method": "bellman-ford"}, {"method": "other"}]))
        for w in ({}, *_weights(c))
        for _ in range(2)
    ],
    "single_source_all_shortest_paths": lambda c: [
        call(c.node(), **w, **c.rng.choice([{}, {"method": "bellman-ford"}, {"method": "other"}]))
        for w in ({}, *_weights(c))
    ],
    "all_pairs_all_shortest_paths": lambda c: [
        call(**w, **c.rng.choice([{}, {"method": "bellman-ford"}])) for w in ({}, *_weights(c))
    ],
    "is_simple_path": lambda c: [call(c.some(4)) for _ in range(5)] + [call([NOWHERE]), call([])],
    "all_simple_paths": lambda c: [
        call(c.node(), t, **limit) for t in (c.node(), c.some()) for limit in _limits(c, "cutoff")
    ],
    "all_simple_edge_paths": lambda c: [
        call(c.node(), t, **limit) for t in (c.node(), c.some()) for limit in _limits(c, "cutoff")
    ],
    "shortest_simple_paths": lambda c: [call(c.node(), c.node(), **w) for w in ({}, *_weights(c))],
    # --- components
    "connected_components": lambda c: [call()],
    "number_connected_components": lambda c: [call()],
    "is_connected": lambda c: [call()],
    "node_connected_component": lambda c: [call(c.node()), call(c.node())],
    "weakly_connected_components": lambda c: [call()],
    "number_weakly_connected_components": lambda c: [call()],
    "is_weakly_connected": lambda c: [call()],
    "strongly_connected_components": lambda c: [call()],
    "kosaraju_strongly_connected_components": lambda c: [call()],
    "number_strongly_connected_components": lambda c: [call()],
    "is_strongly_connected": lambda c: [call()],
    "attracting_components": lambda c: [call()],
    "number_attracting_components": lambda c: [call()],
    "is_attracting_component": lambda c: [call()],
    "is_semiconnected": lambda c: [call()],
    "condensation": lambda c: [call(), call([[node] for node in c.G]), call([])],
    "biconnected_component_edges": lambda c: [call()],
    "biconnected_components": lambda c: [call()],
    "is_biconnected": lambda c: [call()],
    "articulation_points": lambda c: [call()],
    "bridges": lambda c: [call()],
    "has_bridges": lambda c: [call()],
    # --- directed acyclic graphs
    "descendants": lambda c: [call(c.node()), call(c.node())],
    "ancestors": lambda c: [call(c.node()), call(c.node())],
    "has_cycle": lambda c: [call()],
    "is_directed_acyclic_graph": lambda c: [call()],
    "topological_generations": lambda c: [call()],
    "topological_sort": lambda c: [call()],
    "lexicographical_topological_sort": lambda c: [call(), call(key=str), call(key=lambda node: -len(str(node)))],
    "is_aperiodic": lambda c: [call()],
    "dag_longest_path": lambda c: (
        [
            call(**c.rng.choice([{}, {"weight": "weight", "default_weight": c.rng.choice([0, 2, -1, 0.5])}]))
            for _ in range(3)
        ]
        + [call(topo_order=c.some(9)), call("weight", 1, Once(c.G))]
    ),
    "dag_longest_path_length": lambda c: [
        call(**c.rng.choice([{}, {"weight": "weight", "default_weight": c.rng.choice([0, 2, -1, 0.5])}]))
        for _ in range(3)
    ],
    "transitive_reduction": lambda c: [call()],
    # --- centralities
    "degree_centrality": lambda c: [call()],
    "in_degree_centrality": lambda c: [call()],
    "out_degree_centrality": lambda c: [call()],
    "closeness_centrality": lambda c: [
        call(),
        call(c.node()),
        call(wf_improved=False),
        call(distance="weight"),
        call(c.node(), "weight"),
        *([call(sp=dict(nx.all_pairs_shortest_path_length(c.G)))] if VERSION >= (3, 7) else []),
    ],
    "harmonic_centrality": lambda c: [
        call(),
        call(c.bunch()),
        call(c.bunch(), "weight"),
        call(sources=c.bunch()),
        call(c.bunch(), "weight", c.some()),
    ],
    "betweenness_centrality": lambda c: [
        call(),
        call(normalized=False),
        call(endpoints=True),
        call(weight="weight"),
        call(weight="weight", normalized=False, endpoints=True),
        call(c.rng.randint(0, len(c.G)), seed=5),
        call(c.rng.randint(0, 5), False, "weight", True, 7),
        call(min(2, len(c.G)), endpoints=True, seed=1),
    ],
    "edge_betweenness_centrality": lambda c: [
        call(),
        call(normalized=False),
        call(weight="weight"),
        call(c.rng.randint(0, len(c.G)), seed=5),
        call(c.rng.randint(0, 5), False, "weight", 7),
    ],
    "betweenness_centrality_subset": lambda c: [
        call(c.some(4), c.some(4)),
        call(c.part(), c.part(), True, "weight"),
        call(c.some(4), c.some(4), normalized=True),
        call([], 1),
    ],
    "edge_betweenness_centrality_subset": lambda c: [
        call(c.some(4), c.some(4)),
        call(c.part(), c.part(), True, "weight"),
        call(c.some(4), c.some(4), normalized=True),
        call([], 1),
    ],
    "pagerank": lambda c: [
        call(),
        call(0.5),
        call(weight=None),
        call(max_iter=3),
        call(max_iter=0),
        call(personalization={node: c.rng.randint(0, 3) for node in c.G}),
        call(nstart={node: c.rng.randint(0, 3) for node in c.some(5)}, tol=1e-9, max_iter=1000),
        call(personalization=dict.fromkeys(c.G, math.inf)),
        call(dangling={node: c.rng.randint(0, 3) for node in c.G}, personalization=dict.fromkeys(c.G, 2)),
    ],
    "eigenvector_centrality": lambda c: [
        call(max_iter=c.rng.choice([1000, 5])),
        call(1000, weight="weight"),
        call(1000, 1e-4, dict(zip(c.G, itertools.count(1)))),
        call(nstart=dict.fromkeys(c.G, 0)),
        call(nstart=dict(zip(c.G, itertools.cycle((1, -1))))),
        call(nstart=dict.fromkeys(c.some(5), 1)),
        call(0),
    ],
    "katz_centrality": lambda c: [
        call(0.05),
        call(0.02, weight="weight"),
        call(0.05, 2.0, normalized=False),
        call(0.05, {node: c.rng.randint(0, 3) for node in c.G}),
        call(0.05, {NOWHERE: 1}),
        call(0.05, max_iter=2),
        call(0.05, nstart=dict(zip(c.G, itertools.count(1)))),
        call(0.05, nstart=dict.fromkeys(c.some(5), 1)),
    ],
    "hits": lambda c: [
        call(1000),
        call(1000, normalized=False),
        call(1000, 1e-5, dict(zip(c.G, itertools.count(1)))),
        call(nstart={}),
        call(nstart=dict.fromkeys(c.G, 0)),
        call(0),
        call(2),
        call(method="svd"),
        call(method="other"),
    ],
    "voterank": lambda c: [call(), call(2), call(0), call(-1), call(99)],
    "laplacian_centrality": lambda c: [
        call(),
        call(False),
        call(weight=None),
        call(nodelist=c.some()),
        call(nodelist=[NOWHERE, *c.some()]),
        call(False, c.some()),
    ],
    "subgraph_centrality": lambda c: [call()],
    "estrada_index": lambda c: [call()],
    "communicability": lambda c: [call()],
    "communicability_betweenness_centrality": lambda c: [call()],
    # --- distances
    "eccentricity": lambda c: [
        call(),
        call(c.bunch()),
        call(c.node()),
        call(weight="weight"),
        call(c.some(), dict(nx.all_pairs_shortest_path_length(c.G))),
        call(sp=3),
        call(sp=dict.fromkeys(c.G, 3)),
    ],
    **{
        name: lambda c: [
            call(),
            call(weight="weight"),
            call(dict(zip(c.G, itertools.cycle((2, 1, 2, 3))))),
            call(usebounds=False),
        ]
        for name in ("diameter", "radius", "periphery", "center")
    },
    "harmonic_diameter": lambda c: [
        call(),
        call(weight="weight"),
        call(dict(nx.all_pairs_shortest_path_length(c.G))),
        call(sp=3),
    ],
    **{
        name: lambda c: [
            call(),
            call(weight="weight"),
            call(sp=dict(nx.all_pairs_shortest_path_length(c.G))),
            call(sp=dict(nx.all_pairs_shortest_path_length(c.G)), weight="weight"),
        ]
        for name in ("barycenter", "centroid")
    },
    "efficiency": lambda c: [call(c.node(), c.node()) for _ in range(4)],
    "global_efficiency": lambda c: [call()],
    "local_efficiency": lambda c: [call()],
    "wiener_index": lambda c: [call(), call("weight")],
    "resistance_distance": lambda c: (
        [call(c.node(), c.node()) for _ in range(3)]
        + [call(NOWHERE), call(c.node(), c.node(), "weight"), call(c.node(), c.node(), "weight", False)]
    ),
    # --- cuts and borders
    "cut_size": lambda c: [call(c.part(), c.part()), call(c.part()), call(c.part(), c.part(), "weight")],
    "volume": lambda c: [call(c.part()), call(c.part(), "weight"), call(c.node())],
    "normalized_cut_size": lambda c: [call(c.part()), call(c.part(), c.part()), call(c.part(), weight="weight")],
    "conductance": lambda c: [call(c.part()), call(c.part(), c.part()), call(c.part(), weight="weight")],
    "edge_expansion": lambda c: [call(c.part()), call(c.part(), c.part()), call(c.part(), weight="weight")],
    "mixing_expansion": lambda c: [call(c.part()), call(c.part(), c.part()), call(c.part(), weight="weight")],
    "node_expansion": lambda c: [call(c.part()), call(c.part())],
    "boundary_expansion": lambda c: [call(c.part()), call(c.part())],
    "node_boundary": lambda c: [call(c.part()), call(c.part(), c.part())],
    "edge_boundary": lambda c: [call(c.part()), call(c.part(), c.part()), call(Once(c.some()), Once(c.some()))],
    # --- triangles, cores
    "triangles": lambda c: [call(), call(c.bunch()), call(c.node())],
    "clustering": lambda c: [call(), call(c.bunch()), call(weight="weight"), call(c.node(), "weight")],
    "average_clustering": lambda c: [
        call(),
        call(c.some()),
        call(weight="weight"),
        call(count_zeros=False),
        call(c.node()),
    ],
    "transitivity": lambda c: [call()],
    "square_clustering": lambda c: [call(), call(c.bunch()), call(c.node())],
    "generalized_degree": lambda c: [call(), call(c.bunch()), call(c.node())],
    "core_number": lambda c: [call()],
    "onion_layers": lambda c: [call()],
    # --- degrees
    "isolates": lambda c: [call()],
    "number_of_isolates": lambda c: [call()],
    "is_isolate": lambda c: [call(c.node()), call(c.node()), call(NOWHERE), call([NOWHERE])],
    "number_of_selfloops": lambda c: [call()],
    "is_empty": lambda c: [call()],
    "is_regular": lambda c: [call()],
    "is_k_regular": lambda c: [call(k) for k in (0, 1, 2, 2.0)],
    # --- trees
    "is_tree": lambda c: [call()],
    "is_forest": lambda c: [call()],
    "is_arborescence": lambda c: [call()],
    "is_branching": lambda c: [call()],
    **{
        name: lambda c: [
            call(),
            call("kruskal", "capacity"),
            call(keys=False),
            call(data=False),
            call(data=1),
            call(keys=False, data=False),
            call("prim"),
            call("boruvka"),
            call("other"),
            call(weight=None),
        ]
        for name in ("minimum_spanning_edges", "maximum_spanning_edges")
    },
    **{
        name: lambda c: [call(), call("capacity"), call("capacity", "other"), call(ignore_nan=True)]
        for name in ("minimum_spanning_tree", "maximum_spanning_tree")
    },
    "number_of_spanning_trees": lambda c: [call(), call(root=c.node()), call(root=c.node(), weight="weight")],
    # --- Euler
    "is_eulerian": lambda c: [call()],
    "has_eulerian_path": lambda c: [call(), call(c.node()), call(c.node())],
    "is_semieulerian": lambda c: [call()],
    # --- two sides
    "color": lambda c: [call()],
    "is_bipartite": lambda c: [call()],
    "sets": lambda c: [call(), call(c.some())],
    "is_bipartite_node_set": lambda c: [
        call(c.part()),
        call([0, 0]),
        call([node for node, side in _sides(c.G).items() if side]),
        call({node for node, side in _sides(c.G).items() if not side}),
    ],
    "density": lambda c: [call(c.part()), call(list(c.G)), call([])],
    # --- matchings
    "maximal_matching": lambda c: [call()],
    "is_matching": lambda c: [call(c.matching()), call(c.matching()), call([(1, 2, 3)]), call([(NOWHERE, 1)])],
    "is_maximal_matching": lambda c: [call(c.matching()), call(c.matching()), call(set()), call([(NOWHERE, 1)])],
    "is_perfect_matching": lambda c: [call(c.matching()), call(c.matching()), call(set()), call([(NOWHERE, 1)])],
    # --- of some kind
    "is_planar": lambda c: [call()],
    "is_chordal": lambda c: [call()],
    "chordal_graph_treewidth": lambda c: [call()],
    "is_dominating_set": lambda c: [call(c.part()), call(list(c.G)[1:]), call(Once(c.some(6)))],
    "is_tournament": lambda c: [call()],
    "score_sequence": lambda c: [call()],
    "girth": lambda c: [call()],
    "is_isomorphic": lambda c: [
        call(_renamed(c)),
        call(shaped(c.rng, c.G, "connected", c.style)),
        call(graph(c.rng, directed=c.G.is_directed(), nodes=len(c.G))),
        call(graph(c.rng, directed=not c.G.is_directed())),
    ],
    "is_d_separator": lambda c: (
        [call(set(c.some(2)), set(c.some(2)), set(c.some(2))) for _ in range(4)]
        + [call(c.node(), c.node(), c.node()), call(c.node(), c.node(), set()), call([1], [2], [3]), call(3.5, 2, 1)]
    ),
    # --- communities
    "is_partition": lambda c: [call(c.split()), call(Once(c.split())), call([list(part) for part in c.split()])],
    "is_cover": lambda c: [call(c.split()), call(Once(c.split())), call([list(part) for part in c.split()])],
    "modularity": lambda c: [
        call(c.split()),
        call(c.split(), None),
        call(c.split(), "weight", 0.5),
        call([list(part) for part in c.split()], resolution=2),
    ],
    "partition_quality": lambda c: [call(c.split()), call(c.split()), call([frozenset(part) for part in c.split()])],
    # --- alike ends
    "average_neighbor_degree": lambda c: [
        call(),
        call(nodes=c.bunch()),
        call(weight="weight"),
        call(*(c.rng.choice(["in", "out", "in+out"]) for _ in range(2))),
        call(*(c.rng.choice(["in", "out", "in+out"]) for _ in range(2)), weight="weight"),
        call("up"),
        call("out", "up"),
    ],
    "average_degree_connectivity": lambda c: [
        call(),
        call(nodes=c.bunch()),
        call(weight="weight"),
        call(*(c.rng.choice(["in", "out", "in+out"]) for _ in range(2))),
        call(*(c.rng.choice(["in", "out", "in+out"]) for _ in range(2)), weight="weight"),
        call("up"),
        call("out", "up"),
    ],
    "degree_assortativity_coefficient": lambda c: [
        call(),
        call(weight="weight"),
        call(c.rng.choice(["in", "out"]), c.rng.choice(["in", "out"])),
    ],
    "numeric_assortativity_coefficient": lambda c: [call("value"), call("kind"), call("huge"), call("missing")],
    "attribute_assortativity_coefficient": lambda c: [call("value"), call("kind"), call("missing")],
    # --- missing edges
    **{
        name: lambda c: [call(), call(c.pairs()), call(set(c.pairs())), call([]), call([(NOWHERE, 1)])]
        for name in (
            "resource_allocation_index",
            "adamic_adar_index",
            "jaccard_coefficient",
            "preferential_attachment",
        )
    },
    # --- others
    "triadic_census": lambda c: [call()],
    "overall_reciprocity": lambda c: [call()],
    "reciprocity": lambda c: [call(), call(c.bunch()), call(c.node())],
    "rich_club_coefficient": lambda c: [call(normalized=False), call(False)],
    "constraint": lambda c: [call(), call(weight="weight"), call(weight="capacity")],
    "effective_size": lambda c: [call(), call(weight="weight"), call(weight="capacity")],
    "voronoi_cells": lambda c: [call(c.some()), call(set(c.some()), **c.rng.choice(WEIGHT_ARGUMENTS)), call([NOWHERE])],
    "weisfeiler_lehman_graph_hash": lambda c: [
        call(),
        call(node_attr="kind"),
        call(None, "value", 2, 8),
        call(node_attr="accent"),
        call(iterations=0),
        call(node_attr="missing"),
    ],
    "weisfeiler_lehman_subgraph_hashes": lambda c: [
        call(),
        call(node_attr="kind"),
        call(None, "value", 2, 8),
        call(None, "kind", 2, 8, True),
        call(iterations=0),
        call(node_attr="missing"),
    ],
    "simrank_similarity": lambda c: [
        call(),
        call(c.node()),
        call(c.node(), c.node()),
        call(None, c.node()),
        call(importance_factor=0.7, max_iterations=3),
    ],
    "k_clique_communities": lambda c: [call(k) for k in (1, 2, 3)],
    "label_propagation_communities": lambda c: [call()],
    "greedy_color": lambda c: [call(), call("largest_first")],
    "harmonic_function": lambda c: [
        call(label_name="kind"),
        call(3, "value"),
        call(label_name="any"),
        call(label_name="missing"),
    ],
    "local_and_global_consistency": lambda c: [
        call(label_name="kind"),
        call(0.5, 3, "value"),
        call(label_name="missing"),
    ],
    "greedy_modularity_communities": lambda c: [
        call(),
        call("weight"),
        call(resolution=0.5),
        call(None, 1, 2),
        call(best_n=c.rng.randint(0, 5)),
        call(None, 1, c.rng.randint(1, 3), c.rng.randint(1, 5)),
    ],
    "common_neighbor_centrality": lambda c: [call(), call(c.pairs()), call(c.pairs(), 1), call([], 0.5), call(alpha=0)],
    "local_constraint": lambda c: [call(c.node(), c.node()), call(c.node(), c.node(), "weight")],
    "effective_graph_resistance": lambda c: [
        call(),
        call("weight"),
        call("weight", False),
        call(invert_weight=False),
    ],
    "kemeny_constant": lambda c: [call(), call(weight="weight")],
    "tree_centroid": lambda c: [call()],
    "is_reachable": lambda c: [call(c.node(), c.node()) for _ in range(3)],
    "tournament_is_strongly_connected": lambda c: [call()],
    **{
        name: lambda c: [call(c.part()), call(list(_top(c))), call(set(_top(c)))]
        for name in ("bipartite_degree_centrality", "bipartite_betweenness_centrality")
    },
    "bipartite_closeness_centrality": lambda c: [call(c.part()), call(_top(c)), call(set(_top(c)), False)],
    # --- cliques and cycles
    **{
        name: lambda c: [call(), call(c.some(2)), call(nodes=[c.node()]), call([NOWHERE]), call([])]
        for name in ("find_cliques", "find_cliques_recursive")
    },
    "node_clique_number": lambda c: [call(), call(c.node()), call(c.some()), call([NOWHERE])],
    "chordal_graph_cliques": lambda c: [call()],
    "simple_cycles": lambda c: [call(), *(call(limit) for limit in (0, 1, 2, 3, 4, 99, -1))],
    "cycle_basis": lambda c: [call(), call(c.node())],
    **{
        name: lambda c: [
            call(),
            call(c.node()),
            *(call(c.bunch(), orientation) for orientation in (None, "original", "reverse", "ignore", "other")),
        ]
        for name in ("find_cycle", "edge_dfs", "edge_bfs")
    },
    "eulerian_circuit": lambda c: [call(), call(c.node()), call(c.node(), True), call(keys=True)],
    "eulerian_path": lambda c: [call(), call(c.node()), call(c.node(), True), call(keys=True)],
    "all_topological_sorts": lambda c: [call()],
    # --- separation and sameness
    "find_minimal_d_separator": lambda c: [
        call(c.node(), c.node()),
        call(set(c.some(2)), set(c.some(2))),
        call(c.node(), c.node(), included=set(c.some(2))),
        call(c.node(), c.node(), restricted=set(c.some(6))),
        call(c.node(), c.node(), included=c.node(), restricted=set(c.G)),
        call([1], [2]),
    ],
    "is_minimal_d_separator": lambda c: [
        call(c.node(), c.node(), set(c.some(2))),
        call(set(c.some(2)), set(c.some(2)), set()),
        call(c.node(), c.node(), c.node()),
        call(c.node(), c.node(), set(c.some(3)), included=set(c.some(1))),
        call(c.node(), c.node(), set(c.some(3)), restricted=set(c.some(6))),
        call([1], [2], [3]),
    ],
    **{
        name: lambda c: [
            call(_renamed(c)),
            call(shaped(c.rng, c.G, "connected", c.style)),
            call(graph(c.rng, directed=c.G.is_directed(), nodes=len(c.G))),
            call(graph(c.rng, directed=not c.G.is_directed())),
        ]
        for name in ("vf2pp_is_isomorphic", "fast_could_be_isomorphic", "faster_could_be_isomorphic")
    },
    "could_be_isomorphic": lambda c: [
        call(_renamed(c)),
        call(_renamed(c), properties=c.rng.choice(["d", "t", "ct", "c", ""])),
        call(graph(c.rng, directed=c.G.is_directed(), nodes=len(c.G))),
    ],
    # --- flows and cuts
    "maximum_flow_value": lambda c: [call(c.node(), c.node()) for _ in range(3)] + [call(c.node(), c.node(), "weight")],
    "minimum_cut": lambda c: [call(c.node(), c.node()) for _ in range(3)] + [call(c.node(), c.node(), "weight")],
    "minimum_cut_value": lambda c: [call(c.node(), c.node()) for _ in range(3)] + [call(c.node(), c.node(), "weight")],
    "edge_connectivity": lambda c: [call(), call(c.node(), c.node()), call(c.node(), c.node()), call(c.node())],
    "node_connectivity": lambda c: [call(), call(c.node(), c.node()), call(c.node(), c.node()), call(c.node())],
    "local_edge_connectivity": lambda c: [call(c.node(), c.node()) for _ in range(4)],
    "local_node_connectivity": lambda c: [call(c.node(), c.node()) for _ in range(4)],
    "average_node_connectivity": lambda c: [call()],
    "all_pairs_node_connectivity": lambda c: [call(), call(c.some())],
    # (With floats and negative costs, NetworkX can go on without an end. Negative capacities are an error.)
    "min_cost_flow_cost": lambda c: (
        [*(call(demand) for demand in ("demand", "even", "odd", "any")), call("even", "capacity", "capacity")]
        if c.style in ("none", "some", "whole", "zero")
        else [call(capacity="weight", weight="capacity")] * (min(_values(c), default=0) < 0)
    ),
}


if "tree_centroid" not in nx.utils.backends._registered_algorithms:
    # Before NetworkX 3.7, the name was that of the function for trees.
    CALLS["centroid"], SHAPES["centroid"] = CALLS["tree_centroid"], SHAPES["tree_centroid"]


def _values(c: Case) -> list[Any]:
    """The weights of the edges."""
    return [own.get("weight", 1) for _, _, own in c.G.edges(data=True)]


def _top(c: Case) -> list[Any]:
    """One side of the graph."""
    return [node for node, side in _sides(c.G).items() if side]


def _sides(G: Any) -> dict[Any, int]:
    """The two sides of a bipartite graph, and any two groups of another one."""
    try:
        sides: dict[Any, int] = nx.bipartite.color(G)
    except nx.NetworkXError:
        return {node: i % 2 for i, node in enumerate(G)}
    return sides


def _renamed(c: Case) -> Any:
    """The same graph with other nodes in another order."""
    nodes = list(c.G)
    c.rng.shuffle(nodes)
    names = {node: f"other {i}" for i, node in enumerate(nodes)}
    H = nx.create_empty_copy(c.G)
    H.clear()
    H.add_nodes_from(names.values())
    H.add_edges_from((names[u], names[v]) for u, v in c.G.edges())
    return H


#: Functions with a part whose order NetworkX takes from a set, so that it does not define it. The page names them.
UNORDERED: frozenset[str] = frozenset(
    {
        "chordal_graph_cliques",
        "condensation",
        "find_cliques",
        "find_cliques_recursive",
        "generalized_degree",
        "k_clique_communities",
        "node_clique_number",
        "simple_cycles",
        "transitive_reduction",
    }
)


def _least(cycle: list[Any], directed: bool) -> list[Any]:
    """A cycle as it begins with the node whose text comes first and goes on with the lesser one of its neighbors, if it
    has no direction."""
    names = [repr(node) for node in cycle]
    start = names.index(min(names))
    turned = cycle[start:] + cycle[:start]
    if not directed and len(cycle) > 2 and repr(turned[-1]) < repr(turned[1]):
        turned[1:] = turned[:0:-1]
    return turned


def in_any_order(name: str, value: Any, directed: bool) -> Any:
    """A result of one of :data:`UNORDERED` with just that part in an order of its own."""
    match name:
        case "simple_cycles":
            return sorted((_least(cycle, directed) for cycle in value), key=repr)
        case "find_cliques" | "find_cliques_recursive":
            return sorted((sorted(clique, key=repr) for clique in value), key=repr)
        case "chordal_graph_cliques" | "k_clique_communities":
            return sorted(value, key=lambda nodes: sorted(map(repr, nodes)))
        case "node_clique_number" if isinstance(value, Mapping):
            return dict(sorted(value.items(), key=repr))
        case "generalized_degree" if not isinstance(value, collections.Counter):
            return {node: in_any_order(name, own, directed) for node, own in value.items()}
        case "generalized_degree":
            return collections.Counter(dict(sorted(value.items())))
        case "condensation":
            # The nodes of one component; the components have an order.
            graph = value.copy()
            graph.graph["mapping"] = dict(
                sorted(value.graph["mapping"].items(), key=lambda own: (own[1], repr(own[0])))
            )
            return graph
        case "transitive_reduction":
            # The neighbors; the nodes have an order.
            graph = value.__class__()
            graph.add_nodes_from(value.nodes(data=True))
            graph.add_edges_from(sorted(value.edges(data=True), key=repr))
            return graph
    return value


#: Why the backend refuses a call, and which words of the page say so in the row of the function.
REFUSALS: dict[str, str] = {
    "NetworkX compares the nodes, which have no order": "nodes without an order",
    "NetworkX divides 0 by 0": "graphs without edges",
    "NetworkX divides 0 by 0 for nodes of different components": "graphs of several components",
    "NetworkX divides by 0": "up to 0",
    "NetworkX divides by 0, or by what rounding has made of it": "one value at one end of all edges",
    "NetworkX divides by the greatest weight, which is 0": "or are all 0",
    "NetworkX divides by the sum of the weights, which is 0": "or are all 0",
    "NetworkX fails on this self-loop": "a self-loop of negative weight",
    "NetworkX has a flow from a node to itself": "a node with itself",
    "NetworkX has another method for some nodes": "`nodes`",
    "NetworkX has no error for a search without iterations": "no iterations",
    "NetworkX has no error for a source that is no node": "a `source` that is no node",
    "NetworkX has no error for nodes without components": "an `scc` without components",
    "NetworkX has no error for something that is no node": "what is no node",
    "NetworkX has no weights of parallel edges here": "weights of multigraphs",
    "NetworkX has the degree of a single node": "a single node",
    "NetworkX has two methods, whose results differ for a graph without nodes": "graphs without nodes",
    "NetworkX has two methods, whose results differ for directed or weighted graphs": "`weight`, directed graphs",
    "NetworkX has two methods, whose results differ for nodes without successors": "nodes with predecessors only",
    "NetworkX looks at a part of the graph": "`nodes`",
    "NetworkX looks at one component after the other": "graphs that are not bipartite",
    "NetworkX looks at the outgoing edges of a directed graph": "directed graphs",
    "NetworkX looks for predecessors, which only a directed graph has": "`nodes` of undirected graphs",
    "NetworkX makes no paths from several sources with negative weights": "negative weights with several sources",
    "NetworkX stops at a graph without nodes and at some self-loops": "self-loops, graphs without nodes",
    "NetworkX stops at a label that is not ASCII": "labels that are not ASCII",
    "NetworkX stops at some self-loops": "self-loops",
    "NetworkX stops at the keys of parallel edges": "multigraphs",
    "NumPy has no room for the squares of such large numbers": "numbers whose squares NumPy does not hold",
    "a node does not have the attribute": "nodes without the attribute",
    "a self-loop makes a node its own neighbor": "multigraphs, self-loops",
    "algorithm: the method boruvka takes edges in the order of a set": "`prim` and `boruvka`",
    "algorithm: the method prim takes edges in the order of a set": "`prim` and `boruvka`",
    "alpha: it must be from 0 to 1": "an `alpha` that is not from 0 to 1",
    "an edge with the weight 0 is none for NetworkX": "an edge with the weight 0",
    "attr: the values would have to go to the nodes of the graph": "`attr`",
    "auxiliary: the network cannot be used again": "`auxiliary`",
    "cliques: the backend finds the cliques itself": "`cliques`",
    "cliques: the library finds the cliques itself": "`cliques`",
    "cutoff: the search does not stop at a cutoff": "`cutoff`",
    "data: the edges come without their attributes": "`data`",
    "ebunch: a node is no other node": "a pair of one node",
    "edge_attr: NetworkX makes a text of the attributes of edges": "`edge_attr`",
    "edge_match: edges can only be compared in Python": "`edge_match`",
    "every edge must have a resistance greater than 0": "whole numbers from 1",
    "flow_func: the algorithm for the flow is not up to the caller": "`flow_func`",
    "for NetworkX, a self-loop of cost 0 can be a part of shortest paths": "self-loops of weight 0",
    "for NetworkX, parallel edges and self-loops count for degrees, but not for flows": "parallel edges and self-loops",
    "importance_factor: it must be from 0 to 1": "an `importance_factor` that is not from 0 to 1",
    "interchange: the library does not interchange colors": "`interchange`",
    "keys: the edges come without their keys": "`keys`",
    "method: the method works with SciPy": "the method `svd`",
    "node_label: nodes can only be compared in Python": "`node_label`",
    "node_match: nodes can only be compared in Python": "`node_match`",
    "normalized: random graphs scale the result": "`normalized=True`",
    "normalized: the greatest eigenvalue scales the result": "`normalized=True`",
    "nstart must have a value for every node of the graph and no other": "an `nstart` for other nodes than all",
    "of parallel edges the longest one counts": "multigraphs",
    "parallel edges and self-loops count for the degrees that decide who comes first": "multigraphs, self-loops",
    "parallel edges count for the degrees that decide who comes first": "multigraphs",
    "residual: the network cannot be used again": "`residual`",
    "resolution: it must be finite": "an infinite `resolution`",
    "root: NetworkX looks at another part of the graph with a root": "`root`",
    "shortest paths with negative weights are not counted": "negative weights",
    "shortest paths with negative weights lead nowhere": "negative weights",
    "sort_neighbors: a function that sorts can only be asked in Python": "`sort_neighbors`",
    "source: NetworkX leaves out nodes of a component with a source": "`source`",
    "strategy: the strategy goes by the order of sets": "strategies but `largest_first`",
    "the A* method takes no negative weights": "negative weights",
    "the Laplacian of a directed graph is another one": "directed graphs",
    "the backend has the triangles and cliques of undirected graphs": "directed graphs",
    "the capacities must be ints from 0 on": "costs and capacities that are no whole numbers",
    "the cores of a directed graph count both directions": "directed graphs",
    "the demands must be ints": "demands that are no `int`",
    "the distances cannot be negative": "negative distances",
    "the distances of all nodes come from one matrix": "the distances of more than one pair",
    "the function takes whole numbers from 0 on as weights": "that are no whole numbers",
    "the graph is no tournament": "graphs that are no tournament",
    "the graph is not chordal, which NetworkX does not always notice": "graphs that are not chordal",
    "the greatest weight can be that of a self-loop": "weights beside self-loops",
    "the labels must be of one type, bool, int, float or str, as NumPy has them": "labels of several types",
    "the library colors undirected graphs": "directed graphs",
    "the library counts the triads of all nodes of a simple graph": "`nodelist`, multigraphs",
    "the library has one capacity from a node to another": "multigraphs",
    "the library has one resistor between two nodes": "multigraphs",
    "the library has the degrees of simple graphs": "multigraphs",
    "the library has the measure for simple graphs without self-loops": "multigraphs, self-loops",
    "the library has the measure for two nodes of a simple graph without self-loops": "a `v` that is no node",
    "the library has the method for undirected graphs": "directed graphs",
    "the library has the values of all nodes of a simple graph with edges": "`nodes`, multigraphs, graphs without",
    "the library has weights that are resistances": "`invert_weight=False`",
    "the library takes simple graphs without self-loops": "directed graphs, multigraphs, self-loops",
    "the library takes undirected graphs": "directed graphs",
    "the method works with NumPy": "the method `floyd-warshall-numpy`",
    "the values for the nodes must be finite": "infinite values for nodes",
    "the values must be of type int or float": "values that are no `int` or `float`",
    "the weights must be greater than 0": "whole numbers from 1",
    "usebounds: the bounds of usebounds are another method": "`usebounds`",
    "walk_type: walk_type is for directed graphs": "directed graphs",
}
#: What the page says of all functions, among its limits.
LIMITS_OF_ALL = re.compile(
    r"the edge attribute .* holds |the function calculates with floats: |\w+: an iterator can be read only once$"
    r"|\w+: (it must be (a|an) |what cannot be hashed|True and False are no |None is no |a function for the weights )"
    r"|digest_size: |(TypeError|ValueError): |the version has an edge attribute with the name 'weight' "
)
#: What it says there of NetworkX 3.6.
LIMITS_OF_3_6 = re.compile(
    r"NetworkX before 3\.7 repeats paths |the method is another one before NetworkX 3\.7"
    r"|NetworkX has no error for a directed graph beside an undirected one|an edge with the weight 0 is none"
)


def undocumented(reason: str, row: str) -> str:
    """Why a call has been refused, if the page does not say so in the row of the function or among the limits."""
    if LIMITS_OF_ALL.match(reason) or (VERSION < (3, 7) and LIMITS_OF_3_6.match(reason)):
        return ""
    return "" if REFUSALS.get(reason, "?") in row else reason


def public(name: str) -> Callable[..., Any]:
    """The function of NetworkX with a name of its registry, with all that is around it."""
    own: Any = nx.utils.backends._registered_algorithms[name]
    module = importlib.import_module(own.__module__)
    function: Callable[..., Any] = getattr(module, own.__name__)
    return function


# --- comparisons --------------------------------------------------------------------------------------


@dataclass
class Outcome:
    """What a call has given: its result, with the items of an iterator, or its error."""

    value: Any = None
    iterator: bool = False
    #: Whether the call itself was over before the error came.
    returned: bool = False
    error: BaseException | None = None
    warned: list[str] = field(default_factory=list)


def outcome(function: Callable[..., Any], *args: Any, **kwargs: Any) -> Outcome:
    out = Outcome()
    args = tuple(iter(arg) if isinstance(arg, Once) else arg for arg in args)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            out.value = function(*args, **kwargs)
            out.returned = True
            if isinstance(out.value, Iterator):
                items, out.value, out.iterator = out.value, [], True
                for item in items:
                    out.value.append(item)
            elif type(out.value) is type({}.values()):
                out.value = list(out.value)
        except Exception as err:
            out.error = err
    # (Those of NumPy are about its own calculation.)
    out.warned = [f"{w.category.__name__}: {w.message}" for w in caught if w.category is not RuntimeWarning]
    return out


def difference(expected: Any, found: Any, tolerance: float = 1e-9) -> str:
    """How two results differ in types, keys, order or values; empty if they do not."""
    if type(expected) is not type(found):
        return f"{type(expected).__name__} {expected!r} is not {type(found).__name__} {found!r}"
    if isinstance(expected, float):
        same = expected == found or math.isclose(expected, found, rel_tol=tolerance, abs_tol=tolerance)
        return "" if same or (math.isnan(expected) and math.isnan(found)) else f"{expected!r} != {found!r}"
    if isinstance(expected, nx.Graph):
        # (Whoever goes on with the graph goes through its nodes and their neighbors in this order.)
        for name in ("graph", "_node", "_adj", *(["_pred"] if expected.is_directed() else [])):
            if why := difference(getattr(expected, name), getattr(found, name), tolerance):
                return f"{name}: {why}"
        return ""
    if isinstance(expected, Mapping):
        if expected.keys() != found.keys():
            return f"keys {list(expected)} != {list(found)}"
        if list(expected) != list(found):
            return f"order {list(expected)} != {list(found)}"
        for key in expected:
            if why := difference(expected[key], found[key], tolerance):
                return f"[{key!r}] {why}"
        return ""
    if isinstance(expected, (list, tuple)):
        if len(expected) != len(found):
            return f"{expected!r} != {found!r}"
        for i, (a, b) in enumerate(zip(expected, found, strict=True)):
            if why := difference(a, b, tolerance):
                return f"[{i}] {why}"
        return ""
    return "" if expected == found else f"{expected!r} != {found!r}"


def text_of(error: BaseException | None) -> str:
    """What an error says. Python 3.14 and later tell, too, whether an object without a hash was looked up in a set or
    in a dict."""
    return re.sub(r"^cannot use '[^']*' as a (?:set element|dict key) \((.*)\)$", r"\1", str(error))


def compare(name: str, expected: Outcome, found: Outcome, directed: bool) -> str:
    """How the outcomes of two calls of a function differ; empty if they do not."""
    a, b = expected.error, found.error
    if type(a) is not type(b):
        return f"{a!r} (after {expected.value!r}) is not {b!r} (after {found.value!r})"
    if text_of(a) != text_of(b):
        return f"the error {a} is not {b}"
    if expected.iterator != found.iterator or expected.returned != found.returned:
        return f"{expected.value!r} is not {found.value!r}: one is an iterator, or its error came with the first item"
    if expected.warned != found.warned:
        return f"warnings {expected.warned} != {found.warned}"
    if name not in UNORDERED:
        return difference(expected.value, found.value)
    if a is not None:
        # What came before the error is not all of it.
        return ""
    if type(expected.value) is not type(found.value):
        return difference(expected.value, found.value)
    return difference(*(in_any_order(name, out.value, directed) for out in (expected, found)))
