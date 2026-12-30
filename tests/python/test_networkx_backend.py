"""The NetworkX backend of the installed package against NetworkX itself.

NetworkX finds the backend by the entry points of the package. Every function that the backend offers is called for
many random graphs with and without it. The tests are skipped when NetworkX is not installed, unless
``CHRONOGRAPH_REQUIRE_NETWORKX=1`` (set by ``scripts/verify.py`` and CI) turns the absence into a failure.
"""

from __future__ import annotations

import collections
import contextlib
import copy
import gc
import importlib.util
import inspect
import itertools
import math
import os
import pickle
import random
import subprocess
import sys
import threading
import time
import unittest
import weakref
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any
from unittest import mock

import chronograph as cg
from _cases import some

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None
else:
    import _networkx_calls as calls

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"
REQUIRE_NUMPY = os.environ.get("CHRONOGRAPH_REQUIRE_NUMPY") == "1"
ROOT = Path(__file__).resolve().parents[2]


def backend() -> Any:
    return nx.utils.backends._load_backend("chronograph")


def native(function: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
    return function(*args, backend="chronograph", **kwargs)


def by_networkx(function: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
    return function(*args, backend="networkx", **kwargs)


@contextlib.contextmanager
def preferred() -> Iterator[None]:
    """NetworkX chooses the backend for each call that it takes, whether or not that is worth the conversion."""
    chosen = nx.config.backend_priority(algos=["chronograph"], generators=["chronograph"])
    with chosen, mock.patch.object(type(backend()), "should_run", staticmethod(lambda name, args, kwargs: True)):
        yield


@unittest.skipIf(nx is None and not REQUIRE_NETWORKX, "networkx is not installed")
class WithNetworkx(unittest.TestCase):
    """NetworkX with its settings as they are at the start, but without the warning about its cache."""

    def setUp(self) -> None:
        assert nx is not None, "CHRONOGRAPH_REQUIRE_NETWORKX=1, but networkx is not installed"
        settings = nx.config(warnings_to_ignore={"cache"})
        settings.__enter__()
        self.addCleanup(settings.__exit__, None, None, None)


class Offer(WithNetworkx):
    def test_the_description_and_the_backend_have_the_same_functions(self) -> None:
        info = nx.utils.backends.backend_info["chronograph"]
        self.assertEqual(sorted(info["functions"]), sorted(vars(backend())))
        self.assertEqual(sorted(info["functions"]), sorted(set(info["functions"]) & set(calls.CALLS)))
        self.assertIn("chronograph", nx.pagerank.backends)
        self.assertIn("Left to NetworkX: negative weights.", nx.betweenness_centrality.__doc__)

    def test_the_parameters_are_those_of_networkx(self) -> None:
        def parameters(function: Callable[..., Any]) -> list[Any]:
            found = inspect.signature(function).parameters.values()
            return [(p.name, p.kind, p.default) for p in found if p.name != "backend"]

        newer = {"closeness_centrality": "sp", "rich_club_coefficient": "n_samples"}
        for name, function in vars(backend()).items():
            with self.subTest(name):
                expected = parameters(nx.utils.backends._registered_algorithms[name].orig_func)
                found = parameters(function)
                if calls.VERSION < (3, 7):
                    found = [p for p in found if p[0] != newer.get(name)]
                self.assertEqual(found, expected)

    def test_the_page_lists_what_is_offered(self) -> None:
        import _chronograph_networkx as info

        if calls.VERSION < (3, 7):
            return  # The page has the names of NetworkX 3.7.
        page = (ROOT / "docs" / "networkx.md").read_text(encoding="utf-8")
        listed: dict[str, dict[str, str]] = {}
        title = ""
        for line in page.partition("## What runs natively")[2].partition("\n## ")[0].splitlines():
            if line.startswith("### "):
                title = line.removeprefix("### ")
            elif line.startswith("| `"):
                name, left = (cell.strip() for cell in line.strip("|").split(" | "))
                listed.setdefault(title, {})[name.strip("`")] = left
        for name in ("networkx.md", "faq.md"):
            self.assertIn(
                f" {len(info.functions('3.7'))} functions of", (ROOT / "docs" / name).read_text(encoding="utf-8")
            )
        groups = info.GROUPS.items()
        self.assertEqual(listed, {title: {written(name): left for name, left in own.items()} for title, own in groups})

    def test_networkx_before_3_6_gets_nothing(self) -> None:
        import _chronograph_networkx as info

        self.assertEqual([info.functions(old) for old in ("2.8.8", "3.5", "3.5.0")], [{}] * 3)
        self.assertEqual(info.functions("3.6rc1"), info.functions("3.6.1"))
        self.assertEqual(info.functions("3.7rc1.dev0"), info.functions("4.0"))
        # Whoever loads the backend there finds it empty.
        program = (
            "import networkx; networkx.__version__ = '3.5.0';"
            "import chronograph._networkx as found; print(vars(found.backend))"
        )
        done = subprocess.run([sys.executable, *isolated(), "-c", program], capture_output=True, text=True)
        self.assertEqual(done.stdout, "{}\n", done.stderr)

    def test_the_page_names_the_functions_that_return_a_graph(self) -> None:
        page = (ROOT / "docs" / "networkx.md").read_text(encoding="utf-8")
        named = page.partition("because they return one:")[2].partition(".")[0].split("`")[1::2]
        registered = nx.utils.backends._registered_algorithms
        self.assertEqual(sorted(named), sorted(n for n in vars(backend()) if registered[n]._returns_graph))

    def test_the_page_names_what_comes_in_another_order(self) -> None:
        page = (ROOT / "docs" / "networkx.md").read_text(encoding="utf-8")
        section = page.partition("## What changes in the results")[2].partition("\n## ")[0]
        points = [part.partition(":")[0] for part in section.partition("order of a Python set")[2].split("\n- ")[1:]]
        self.assertEqual({name for part in points for name in part.split("`")[1::2]}, calls.UNORDERED)

    def test_the_page_says_what_becomes_of_every_function_with_a_native_namesake(self) -> None:
        if calls.VERSION < (3, 7):
            return  # Likewise.
        page = (ROOT / "docs" / "networkx.md").read_text(encoding="utf-8")
        section = page.partition("## What does not run natively")[2].partition("\n## ")[0]
        registered = nx.utils.backends._registered_algorithms
        rest = {
            name
            for name, function in registered.items()
            if hasattr(cg.algorithms, name) or hasattr(cg.generators, name)
            if name not in vars(backend())
        }
        listed = {part for line in section.splitlines() if line.startswith("- ") for part in line.split("`")[1::2]}
        self.assertEqual(sorted(rest - listed), [])
        self.assertEqual(sorted(listed & set(vars(backend()))), [])


def written(name: str) -> str:
    """How a function with a name of the registry is written after ``nx.``."""
    function = calls.public(name)
    for place in ("", "bipartite.", "community.", "connectivity.", "node_classification.", "tournament.", "tree."):
        module = getattr(nx, place[:-1]) if place else nx
        if getattr(module, function.__name__, None) is function:
            return f"{place}{function.__name__}"
    return f"{function.__module__.removeprefix('networkx.')}.{function.__name__}"


def starts_anywhere(name: str, G: Any, kwargs: dict[str, Any]) -> bool:
    """Whether NetworkX starts from random numbers and can end elsewhere each time. The backend refuses these calls."""
    return kwargs.get("method") == "svd" or (name == "laplacian_centrality" and bool(G.is_directed()))


#: How many random graphs every function gets.
GRAPHS = 120


class SameResults(WithNetworkx):
    def documented(self, name: str, graph: Any, args: Any, kwargs: Any, error: BaseException | None) -> None:
        """What the page says of the function has the reason for a refusal."""
        import _chronograph_networkx as info

        if isinstance(error, NotImplementedError):
            args = tuple(iter(arg) if isinstance(arg, calls.Once) else arg for arg in args)
            reason = error.__cause__ or backend().can_run(name, (graph, *args), kwargs)
            self.assertEqual(calls.undocumented(str(reason), info.functions(nx.__version__)[name]), "", name)

    def check(self, name: str, count: int) -> None:
        function = calls.public(name)
        done: collections.Counter[tuple[str, str]] = collections.Counter()
        for i, case in enumerate(calls.cases(name, count)):
            version = None
            if i % 3 == 0:
                with contextlib.suppress(cg.ChronographError, TypeError, ValueError):
                    version = cg.from_networkx(case.G, node_id=str, attributes=True)
            if version is not None:
                case.G = cg.to_networkx(version)
            for args, kwargs in calls.CALLS[name](case):
                if i % 2:
                    # What was converted for another call can hold more than NetworkX announces for this one.
                    case.G.__networkx_cache__.clear()
                expected = calls.outcome(function, case.G, *args, backend="networkx", **kwargs)
                # NetworkX needs NumPy or SciPy for some functions. The backend does not, and answers without them.
                alone = isinstance(expected.error, ImportError)
                self.assertFalse(alone and REQUIRE_NUMPY, expected.error)
                for kind, graph in (("graph", case.G), ("version", version)):
                    if graph is None:
                        continue
                    if graph is version:
                        # (To leave it to NetworkX would take a conversion the other way round.)
                        self.assertIs(backend().should_run(name, (graph, *args), kwargs), True, name)
                    found = calls.outcome(function, graph, *args, backend="chronograph", **kwargs)
                    if isinstance(found.error, NotImplementedError):
                        done[kind, "refused"] += 1
                        self.documented(name, graph, args, kwargs, found.error)
                        if alone or graph is version or starts_anywhere(name, case.G, kwargs):
                            continue
                        # It leaves the call to NetworkX as it was.
                        with preferred():
                            found = calls.outcome(function, graph, *args, **kwargs)
                    self.assertNotIsInstance(found.error, ImportError)
                    done[kind, "error" if found.error else "result"] += 1
                    why = "" if alone else calls.compare(name, expected, found, case.G.is_directed())
                    if why:
                        lists = {u: list(near) for u, near in case.G._adj.items()}
                        self.fail(f"case {i}, a {kind}: {case.G} {lists} {args} {kwargs}: {why}")
        if count == GRAPHS:  # (A part of them can miss a kind.)
            # Many calls have a result, and not only an error.
            self.assertGreater(done["graph", "result"], count // 12, done)
            if name != "find_negative_cycle":  # (A version has no negative weights.)
                self.assertGreater(done["version", "result"], count // 60, done)

    def test_every_function_gives_what_networkx_gives(self) -> None:
        for name in sorted(vars(backend())):
            with self.subTest(name):
                self.check(name, some(GRAPHS))

    def test_whatever_an_argument_is_the_outcome_is_that_of_networkx(self) -> None:
        for name in sorted(vars(backend())):
            function = calls.public(name)
            for G, what, made in calls.strange(name, max(1, some(4))):
                with self.subTest(name, what=what, graph=type(G).__name__):
                    outcomes = []
                    for run in (by_networkx, native):
                        args, kwargs = made()
                        outcomes.append(calls.outcome(run, function, G, *args, **kwargs))
                    args, kwargs = made()
                    self.documented(name, G, args, kwargs, outcomes[1].error)
                    if isinstance(outcomes[0].error, ImportError) or starts_anywhere(name, G, kwargs):
                        continue
                    args, kwargs = made()
                    with preferred():
                        found = calls.outcome(function, G, *args, **kwargs)
                    self.assertEqual(calls.compare(name, outcomes[0], found, G.is_directed()), "")

    def test_nothing_that_networkx_asks_before_a_call_raises(self) -> None:
        G = nx.path_graph(3)
        nonsense: list[tuple[tuple[Any, ...], dict[str, Any]]] = [
            ((), {}),
            ((None,), {}),
            ((G,), {"no such": 1}),
            ((G, *range(20)), {}),
            ((G, G, [], {}), {}),
            ((G, *[object()] * 3), {}),
        ]
        for name in vars(backend()):
            for args, kwargs in nonsense:
                for ask in (backend().can_run, backend().should_run):
                    self.assertIsInstance(ask(name, args, kwargs), (bool, str), name)
        for wrong in ({"no such": 1}, {}):
            # NetworkX has the error for it.
            expected = calls.outcome(by_networkx, nx.dijkstra_path_length, G, 0, **wrong).error
            with preferred():
                self.assertEqual(str(calls.outcome(nx.dijkstra_path_length, G, 0, **wrong).error), str(expected))


class Weights(WithNetworkx):
    def test_methods_for_all_shortest_paths(self) -> None:
        G = nx.DiGraph()
        G.add_weighted_edges_from([(1, 2, 5), (1, 3, 1), (3, 2, 1)])
        for function, args in (
            (nx.all_shortest_paths, (1, 2)),
            (nx.single_source_all_shortest_paths, (1,)),
            (nx.all_pairs_all_shortest_paths, ()),
        ):
            for method in ("unweighted", "dijkstra", "bellman-ford"):
                for weight in (None, "weight"):
                    with self.subTest(function.__name__, method=method, weight=weight):
                        expected = list(by_networkx(function, G, *args, weight=weight, method=method))
                        self.assertEqual(list(native(function, G, *args, weight=weight, method=method)), expected)
            if args:
                for run in (by_networkx, native):
                    with self.assertRaisesRegex(nx.NodeNotFound, "^Source 4 not in G$"):
                        list(run(function, G, 4, *args[1:], weight="weight", method="unweighted"))

    def test_harmonic_centrality_with_only_infinite_or_zero_distances(self) -> None:
        G = nx.DiGraph()
        G.add_weighted_edges_from([(1, 2, math.inf), (1, 3, 0)])
        expected = by_networkx(nx.harmonic_centrality, G, distance="weight")
        found = native(nx.harmonic_centrality, G, distance="weight")
        self.assertEqual(found, expected)
        for node in G:
            self.assertIs(type(found[node]), type(expected[node]))

    def test_whole_numbers_are_exact_whatever_their_size(self) -> None:
        G = nx.DiGraph([("s", "a", {"weight": 2**53}), ("a", "t", {"weight": 1}), ("s", "t", {"weight": 2**53 + 2})])
        self.assertEqual(native(nx.dijkstra_path_length, G, "s", "t"), 2**53 + 1)
        self.assertEqual(native(nx.dijkstra_path, G, "s", "t"), ["s", "a", "t"])
        G["s"]["a"]["weight"] = 2**64 - 1
        G.__networkx_cache__.clear()
        self.assertEqual(native(nx.bellman_ford_path_length, G, "s", "a"), 2**64 - 1)
        G.add_edge("a", "t", weight=-1)
        self.assertEqual(native(nx.bellman_ford_path_length, G, "s", "t"), 2**53 + 2)
        self.assertEqual(native(nx.dag_longest_path_length, G), 2**64 - 1)
        G.add_edge("s", "a", weight=2**64)
        self.refused("weight", nx.dijkstra_path_length, G, "s", "a")

    def refused(self, why: str, function: Callable[..., Any], *args: Any, **kwargs: Any) -> None:
        with self.assertRaises(NotImplementedError) as caught:
            result = native(function, *args, **kwargs)
            if isinstance(result, Iterator):
                next(result)
        self.assertIn(why, f"{caught.exception} {caught.exception.__cause__}")

    def test_what_floats_do_not_hold_is_not_made_one(self) -> None:
        G = nx.Graph()
        G.add_weighted_edges_from([(1, 2, 2**53 + 1), (2, 3, 1), (1, 3, 1)])
        for function in (nx.clustering, nx.community.modularity, nx.pagerank, nx.laplacian_centrality):
            args = ([{1, 2}, {3}],) if function is nx.community.modularity else ()
            with self.subTest(function.__name__):
                self.refused("2**53", function, G, *args, weight="weight")

    def test_other_values_are_left_to_networkx(self) -> None:
        values = [True, None, math.nan, "3", 2.5 + 1j, float("1e400"), [1], 2**70]
        for value in values:
            G = nx.Graph([(1, 2, {"weight": value}), (2, 3)])
            with self.subTest(value):
                if value == math.inf:
                    self.assertEqual(native(nx.dijkstra_path_length, G, 1, 2), math.inf)
                else:
                    self.refused("weight", nx.dijkstra_path_length, G, 1, 2)
        G = nx.path_graph(3)
        with self.assertRaises(NotImplementedError):
            native(nx.dijkstra_path_length, G, 0, 2, weight=lambda u, v, d: 1)
        self.assertEqual(native(nx.dijkstra_path_length, G, 0, 2, weight="missing"), 2)

    def test_none_is_a_name_like_any_other_where_networkx_does_not_say_that_it_means_1(self) -> None:
        D = nx.DiGraph([("a", "b", {"capacity": 5, "weight": 10}), ("b", "c", {"capacity": 5, "weight": 10})])
        nx.set_node_attributes(D, {"a": -3, "c": 3}, "demand")
        named = D.copy()
        named["a"]["b"][None] = 4
        version = cg.from_networkx(D, attributes=True)
        cases: list[tuple[Any, tuple[Any, ...], dict[str, Any]]] = [
            (nx.dag_longest_path, (), {"weight": None, "default_weight": -1}),
            (nx.dag_longest_path_length, (), {"weight": None, "default_weight": 5}),
            (nx.min_cost_flow_cost, (), {"weight": None}),
            (nx.min_cost_flow_cost, (), {"capacity": None}),
            (nx.maximum_flow_value, ("a", "c"), {"capacity": None}),
            (nx.dijkstra_path_length, ("a", "c"), {"weight": None}),
        ]
        for function, args, kwargs in cases:
            for graph, same in ((D, D), (named, named), (version, D)):
                with self.subTest(function.__name__, **kwargs, graph=str(graph)):
                    expected = calls.outcome(by_networkx, function, same, *args, **kwargs)
                    # (A flow without capacities is left to NetworkX.)
                    with preferred(), nx.config(fallback_to_nx=True):
                        found = calls.outcome(function, graph, *args, **kwargs)
                    self.assertEqual(calls.compare(function.__name__, expected, found, directed=True), "")

    def test_a_default_counts_by_its_type_whatever_was_asked_before(self) -> None:
        for defaults in itertools.permutations([1, 1.0, True]):
            D = nx.DiGraph([(0, 1), (1, 2)])
            for default in defaults:
                with self.subTest(defaults, default=default), preferred():
                    expected = by_networkx(nx.dag_longest_path_length, D, default_weight=default)
                    self.assertEqual(repr(nx.dag_longest_path_length(D, default_weight=default)), repr(expected))
                    self.assertEqual(repr(native(nx.dijkstra_path_length, D, 0, 2)), "2")

    def test_the_least_of_parallel_edges_counts_for_paths_and_their_sum_for_strengths(self) -> None:
        G = nx.MultiGraph()
        G.add_weighted_edges_from([(1, 2, 5), (1, 2, 3), (2, 3, 1)])
        self.assertEqual(native(nx.dijkstra_path_length, G, 1, 3), 4)
        self.assertEqual(
            native(nx.community.modularity, G, [{1, 2}, {3}]), by_networkx(nx.community.modularity, G, [{1, 2}, {3}])
        )

    def test_the_order_of_the_edges_decides_between_votes_that_differ_by_rounding(self) -> None:
        G = nx.Graph([(0, 5), (0, 1), (0, 3), (0, 4), (1, 3), (1, 4), (1, 7), (1, 6), (1, 2)])
        G.add_edges_from([(2, 6), (2, 7), (3, 4), (3, 6), (3, 7), (4, 6), (4, 7), (5, 7), (6, 7)])
        G = nx.relabel_nodes(G, dict(zip(range(8), "hgfedcba", strict=True)))
        for graph in (G, nx.MultiGraph(G)):
            self.assertEqual(native(nx.voterank, graph), by_networkx(nx.voterank, graph))

    def test_weights_that_add_up_to_0_are_no_energy(self) -> None:
        G = nx.Graph()
        G.add_weighted_edges_from([(1, 2, -1), (3, 4, 1.0)])
        # (NetworkX needs NumPy for this one.)
        for run in (native, by_networkx) if importlib.util.find_spec("numpy") else (native,):
            with self.assertRaisesRegex(ZeroDivisionError, "zero full energy"):
                run(nx.laplacian_centrality, G)
            self.assertEqual(run(nx.laplacian_centrality, G, normalized=False), dict.fromkeys(G, 0))

    def test_a_shorter_way_whose_gain_is_rounded_away_counts_as_for_networkx(self) -> None:
        # From b to t, the way over c is a little shorter: 1.4 + 0.2 < 1.6. From s it is 2.7 either way. One search of
        # NetworkX goes over c then, and the other one does not.
        G = nx.DiGraph()
        G.add_weighted_edges_from([("s", "b", 1.1), ("b", "t", 1.6), ("b", "c", 0.2), ("c", "t", 1.4)])
        straight, over = ["s", "b", "t"], ["s", "b", "c", "t"]
        for run in (native, by_networkx):
            self.assertEqual(run(nx.bidirectional_dijkstra, G, "s", "t"), (2.7, over))
            self.assertEqual(list(run(nx.shortest_simple_paths, G, "s", "t", weight="weight")), [straight, over])

    def test_the_ways_around_a_long_ring_that_cost_nothing(self) -> None:
        for n in (6, 100):
            G = nx.cycle_graph(n)
            nx.set_edge_attributes(G, 0, "weight")
            for source, target in ((0, n // 2), (n - 1, 1)):
                with preferred():  # (NetworkX 3.6 keeps this one.)
                    found = list(nx.all_shortest_paths(G, source, target, weight="weight"))
                self.assertEqual(found, list(by_networkx(nx.all_shortest_paths, G, source, target, weight="weight")))
                steps = abs(target - source)
                self.assertEqual({len(path) for path in found}, {steps + 1, n - steps + 1})


class Changes(WithNetworkx):
    """A graph that changes between calls. What was converted before must not count any more."""

    def same(self, G: Any, *more: Any) -> None:
        """Compares some functions for the graph as it is now."""
        for graph in (G, *more):
            undirected = not graph.is_directed()
            start = next(iter(graph), None)
            probes: list[tuple[Any, tuple[Any, ...], dict[str, Any]]] = [
                (nx.shortest_path_length, (), {"weight": "weight"}),
                (nx.pagerank, (), {"max_iter": 500}),
            ]
            if undirected:
                probes += [(nx.connected_components, (), {}), (nx.triangles, (), {})]
            else:
                probes += [(nx.strongly_connected_components, (), {}), (nx.topological_generations, (), {})]
            if start is not None:
                probes.append((nx.bfs_edges, (start,), {}))
                probes.append((nx.attribute_assortativity_coefficient, ("kind",), {}))
            for function, args, kwargs in probes:
                expected = calls.outcome(function, graph, *args, backend="networkx", **kwargs)
                found = calls.outcome(function, graph, *args, backend="chronograph", **kwargs)
                if isinstance(expected.error, ImportError) or isinstance(found.error, NotImplementedError):
                    continue
                why = calls.compare(function.__name__, expected, found, graph.is_directed())
                self.assertEqual(why, "", f"{function.__name__} of {graph}")

    def test_every_way_to_change_a_graph_is_noticed(self) -> None:
        def edge(G: Any) -> tuple[Any, ...]:
            edges = G.edges(keys=True) if G.is_multigraph() else G.edges()
            return next(iter(edges), (0, 1))

        changes: dict[str, Callable[[Any], Any]] = {
            "add_node": lambda G: G.add_node("new", kind="a"),
            "add_nodes_from": lambda G: G.add_nodes_from(["x", ("y", {"kind": "b"})]),
            "add_edge": lambda G: G.add_edge("new", 0, weight=2),
            "add_edges_from": lambda G: G.add_edges_from([(0, 3), (3, 5, {"weight": 7})]),
            "add_weighted_edges_from": lambda G: G.add_weighted_edges_from([(0, 4, 9), (1, 5, 3)]),
            "a new weight": lambda G: G.add_edge(*edge(G), weight=50),
            "remove_edge": lambda G: G.remove_edge(*edge(G)),
            "remove_edges_from": lambda G: G.remove_edges_from([edge(G)]),
            "remove_node": lambda G: G.remove_node(2),
            "remove_nodes_from": lambda G: G.remove_nodes_from([1, "nowhere"]),
            "update": lambda G: G.update(edges=[(5, 0)], nodes=["z"]),
            "set_node_attributes": lambda G: nx.set_node_attributes(G, "b", "kind"),
            "set_edge_attributes": lambda G: nx.set_edge_attributes(G, 3, "weight"),
            "remove_edge_attributes": lambda G: nx.remove_edge_attributes(G, "weight"),
            "remove_node_attributes": lambda G: nx.remove_node_attributes(G, "kind"),
            "relabel_nodes": lambda G: nx.relabel_nodes(G, {0: "zero", 3: "three"}, copy=False),
            "contracted_nodes": lambda G: nx.contracted_nodes(G, "x", "y", copy=False),
            "clear_edges": lambda G: G.clear_edges(),
            "add_star": lambda G: nx.add_star(G, [0, "x", "zero"]),
            "add_path": lambda G: nx.add_path(G, ["three", "a", "b", "c"], weight=2),
            "clear": lambda G: G.clear(),
        }
        for kind in (nx.Graph, nx.DiGraph, nx.MultiGraph, nx.MultiDiGraph):
            G = kind(nx.gnp_random_graph(9, 0.4, seed=3, directed=True))
            nx.set_node_attributes(G, {node: "ab"[node % 2] for node in G}, "kind")
            views = [G.subgraph([0, 1, 2, 3, 5]), nx.subgraph_view(G, filter_node=lambda node: node != 1)]
            if G.is_directed():
                views.append(G.reverse(copy=False))
            else:
                views.append(G.to_directed(as_view=True))
            for name, change in changes.items():
                with self.subTest(kind.__name__, change=name):
                    self.same(G, *views)
                    kept = dict(G.__networkx_cache__["backends"]["chronograph"])
                    self.assertTrue(kept)
                    change(G)
                    self.same(G, *views)

    def test_a_view_whose_edges_differ_at_their_ends_is_left_to_networkx(self) -> None:
        for kind in (nx.DiGraph, nx.MultiDiGraph):
            G = kind()
            G.add_weighted_edges_from([(1, 2, 3), (2, 3, 1)])
            view = G.to_undirected(as_view=True)
            self.assertEqual(native(nx.dijkstra_path_length, view, 3, 1), 4)
            G.add_edge(2, 1, weight=7)
            with self.assertRaises(NotImplementedError):
                native(nx.dijkstra_path_length, view, 3, 1)

    def test_random_changes_between_random_calls(self) -> None:
        for seed in range(some(24)):
            rng = random.Random(seed)
            G = calls.graph(rng, directed=seed % 2 == 0, multigraph=seed % 4 > 1, style="whole")
            for _ in range(12):
                nodes = [*G, "a", "b"]
                u, v = rng.choice(nodes), rng.choice(nodes)
                match rng.randrange(5):
                    case 0 | 1:
                        G.add_edge(u, v, weight=rng.randint(1, 5))
                    case 2 if G.has_edge(u, v):
                        G.remove_edge(u, v)
                    case 3 if u in G:
                        G.remove_node(u)
                    case 4:
                        nx.set_edge_attributes(G, {edge: rng.randint(1, 9) for edge in G.edges}, "weight")
                self.same(G)

    def test_a_direct_change_is_noticed_once_the_cache_is_cleared(self) -> None:
        # The protocol of NetworkX leaves this one to the caller, and warns of it.
        G = nx.path_graph(3)
        self.assertEqual(native(nx.dijkstra_path_length, G, 0, 2), 2)
        G[0][1]["weight"] = 10
        G.__networkx_cache__.clear()
        self.assertEqual(native(nx.dijkstra_path_length, G, 0, 2), 11)
        G[0][1]["weight"] = 20
        with nx.config(cache_converted_graphs=False):
            self.assertEqual(native(nx.dijkstra_path_length, G, 0, 2), 21)

    def test_copies_do_not_share_what_was_converted(self) -> None:
        G = nx.path_graph(4)
        native(nx.pagerank, G)
        self.assertTrue(G.__networkx_cache__["backends"]["chronograph"])
        for other in (copy.deepcopy(G), pickle.loads(pickle.dumps(G)), G.copy()):
            other.add_edge(0, 3)
            self.same(other, G)
        self.assertEqual(native(nx.shortest_path_length, G, 0, 3), 3)
        # A shallow copy has the same edges, and changes with the graph.
        copy.copy(G).add_edge(0, 3)
        self.assertEqual(native(nx.shortest_path_length, G, 0, 3), 1)

    def test_an_interrupted_conversion_is_tried_again(self) -> None:
        G = nx.gnp_random_graph(400, 0.2, seed=1)
        with self.assertRaises((cg.ComputationTimeoutError, NotImplementedError)), cg.cancellation(timeout=0):
            native(nx.connected_components, G)
        self.assertEqual(native(nx.number_connected_components, G), 1)
        self.assertEqual(len(next(iter(native(nx.connected_components, G)))), 400)

    def test_a_class_with_an_adjacency_of_its_own_is_left_to_networkx(self) -> None:
        class Upside(nx.Graph):  # type: ignore[misc]
            def neighbors(self, n: Any) -> Any:
                return iter(reversed(list(super().neighbors(n))))

        class Named(nx.Graph):  # type: ignore[misc]
            title = "a graph"

        self.assertEqual(native(nx.number_connected_components, Named([(1, 2)])), 1)
        with self.assertRaises(NotImplementedError):
            native(nx.number_connected_components, Upside([(1, 2)]))
        with nx.config(backend_priority=["chronograph"]):
            self.assertEqual(nx.number_connected_components(Upside([(1, 2)])), 1)

    def test_a_class_that_needs_arguments_has_the_same_errors(self) -> None:
        class Tagged(nx.Graph):  # type: ignore[misc]
            def __init__(self, tag: str) -> None:
                super().__init__(tag=tag)

        G = Tagged("x")
        G.add_edges_from([(0, 1), (2, 3)])
        for function, *args in ((nx.community.modularity, [{0}]), (nx.barycenter,), (nx.diameter,)):
            expected = calls.outcome(by_networkx, function, G, *args)
            self.assertIsNotNone(expected.error)
            found = calls.outcome(native, function, G, *args)
            self.assertEqual(calls.compare(function.__name__, expected, found, directed=False), "")


class Versions(WithNetworkx):
    def example(self) -> cg.Snapshot:
        return cg.from_edges([("a", "b", 2), ("b", "c", 1), ("a", "c", 4), ("c", "d", 1)])

    def test_a_version_needs_no_name_of_the_backend(self) -> None:
        version = self.example()
        self.assertEqual(nx.dijkstra_path(version, "a", "d"), ["a", "b", "c", "d"])
        self.assertEqual(nx.shortest_path_length(version, "a", "d"), 2)
        self.assertEqual(list(nx.topological_sort(version)), ["a", "b", "c", "d"])
        same = cg.to_networkx(version)
        self.assertEqual(nx.closeness_centrality(version), by_networkx(nx.closeness_centrality, same))
        self.assertEqual(list(nx.pagerank(version)), ["a", "b", "c", "d"])
        with self.assertRaisesRegex(nx.NetworkXNotImplemented, "directed"):
            nx.connected_components(version)
        with self.assertRaisesRegex(nx.NodeNotFound, "x"):
            nx.shortest_path(version, "a", "x")

    def test_versions_of_other_times_and_branches(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b")
        first = g.commit(timestamp=10)
        g.add_nodes(["c", "d"])
        g.add_edge("c", "d")
        second = g.commit(timestamp=20)
        other = first.branch()
        other.add_node("c")
        other.add_edge("b", "c")
        third = other.commit(timestamp=30)
        self.assertEqual([nx.number_connected_components(v) for v in (first, second, third)], [1, 2, 1])
        then = second.as_of(15)
        assert then is not None
        self.assertEqual(list(nx.connected_components(then)), [{"a", "b"}])
        self.assertEqual(sorted(nx.node_connected_component(third, "a")), ["a", "b", "c"])

    def test_attributes_and_parallel_edges_of_versions(self) -> None:
        g = cg.Graph(directed=False, multigraph=True)
        g.add_node("a", {"kind": "x"})
        g.add_nodes(["b", "c"])
        g.add_parallel_edge("a", "b", 5, {"length": 2.5}, key="slow")
        g.add_parallel_edge("a", "b", 3, {"length": 7.0}, key="fast")
        g.add_parallel_edge("b", "c", 1, {"length": 0.5})
        version = g.commit()
        G = cg.to_networkx(version)
        for weight in ("weight", "length", None):
            for function in (nx.dijkstra_path_length, nx.bellman_ford_path_length):
                expected = by_networkx(function, G, "a", "c", weight=weight)
                self.assertEqual(function(version, "a", "c", weight=weight), expected)
            expected = list(by_networkx(nx.minimum_spanning_edges, G, weight=weight))
            self.assertEqual(list(nx.minimum_spanning_edges(version, weight=weight)), expected)
        self.assertEqual(list(nx.edge_dfs(version)), list(by_networkx(nx.edge_dfs, G)))

    def test_an_attribute_named_weight_beside_the_weights_is_refused(self) -> None:
        version = cg.from_edges([("a", "b", 2, {"weight": 9.5})])
        with self.assertRaises(NotImplementedError):
            nx.dijkstra_path_length(version, "a", "b")
        self.assertEqual(nx.shortest_path_length(version, "a", "b"), 1)

    def test_functions_that_the_backend_lacks_convert_a_version_once_if_that_is_allowed(self) -> None:
        version = self.example()
        with self.assertRaises(NotImplementedError):
            nx.trophic_levels(version)
        made = []
        to_networkx = cg.to_networkx

        def counted(snapshot: cg.Snapshot) -> Any:
            made.append(snapshot)
            return to_networkx(snapshot)

        G = to_networkx(version)
        with mock.patch("chronograph._networkx._copy.to_networkx", counted), nx.config(fallback_to_nx=True):
            for _ in range(2):
                self.assertEqual(nx.flow_hierarchy(version), by_networkx(nx.flow_hierarchy, G))
                self.assertEqual(sorted(nx.line_graph(version)), sorted(G.edges))
            self.assertEqual(len(made), 1)
            with nx.config(cache_converted_graphs=False):
                nx.flow_hierarchy(version)
            self.assertEqual(len(made), 2)

    def test_what_a_caller_does_to_the_converted_graph_does_not_reach_the_next_call(self) -> None:
        from chronograph._networkx._copy import networkx_graph

        g = self.example().branch()
        g.set_node_attr("a", "seen", [1, {"by": 2}])
        g.set_node_attr("a", "size", 1.0)
        version = g.commit()
        changes: list[Callable[[Any], Any]] = [
            lambda G: G.add_edge("a", "d"),
            lambda G: G.remove_node("b"),
            lambda G: G["a"]["b"].update(weight=3),
            lambda G: G["b"]["c"].update(weight=True),
            lambda G: G["a"]["b"].update(weight=2.0),
            lambda G: G["a"]["b"].update(color="red"),
            lambda G: G.nodes["a"].update(size=1),
            lambda G: G.nodes["a"]["seen"].__setitem__(0, True),
            lambda G: G.nodes["a"]["seen"][1].update(by=2.0),
            lambda G: G.nodes["a"].update(color="red"),
            lambda G: G.graph.update(name="x"),
            lambda G: (G.remove_edge("a", "b"), G.add_edge("a", "b", weight=2)),
            lambda G: (G.remove_node("a"), G.add_node("a"), G.add_weighted_edges_from([("a", "b", 2), ("a", "c", 4)])),
        ]
        for change in changes:
            G = networkx_graph(version)
            self.assertIs(networkx_graph(version), G)
            change(G)
            other = networkx_graph(version)
            self.assertIsNot(other, G)
            self.assertEqual(calls.difference(cg.to_networkx(version), other), "")
        self.assertIsNot(networkx_graph(version.without_history()), networkx_graph(version))

    def test_what_was_made_of_a_version_goes_with_it(self) -> None:
        from chronograph._networkx._copy import networkx_graph

        first = self.example()
        g = first.branch()
        g.add_node("e")
        second = g.commit()
        nx.pagerank(first)
        G = networkx_graph(first)
        # What leads back to the version, also over a later one that has it as its past, is for the garbage collector.
        G.graph["then"], G.graph["now"] = first, second
        gone = [weakref.ref(made) for made in (first, second, G)]
        del second, G, g
        gc.collect()
        self.assertNotIn(None, [ref() for ref in gone])
        del first
        gc.collect()
        self.assertEqual([ref() for ref in gone], [None] * 3)

    def test_what_was_made_of_a_version_is_there_for_the_next_call(self) -> None:
        from chronograph._networkx._graph import Version

        g = cg.Graph(directed=False, multigraph=True)
        g.add_nodes(["a", "b"])
        g.add_parallel_edge("a", "b", 5, {"length": 2})
        g.add_parallel_edge("a", "b", 3, {"length": 7})
        for version in (g.commit(), self.example()):
            made = []
            for _ in range(2):
                graph = Version(version)
                costs = graph.costs("length")
                made.append([graph.lists, costs, graph.costs("weight"), graph.library(costs).snapshot])
            for one, other in zip(*made, strict=True):
                self.assertIs(one, other)
            # The costs for all defaults that a caller tries would fill the memory.
            tried = [graph.costs("width", default) for default in (0, 1, 0, *range(2, 40), 0)]
            self.assertIs(tried[2], tried[0])
            self.assertIsNot(tried[-1], tried[0])
            with nx.config(cache_converted_graphs=False):
                self.assertIsNot(Version(version).lists, made[0][0])

    def test_a_version_beside_a_graph(self) -> None:
        version = self.example()
        G = nx.relabel_nodes(cg.to_networkx(version), {"a": 1, "b": 2, "c": 3, "d": 4})
        self.assertTrue(native(nx.is_isomorphic, version, G))
        with self.assertRaises(TypeError):
            nx.is_isomorphic(version, G)
        with nx.config(backend_priority=["chronograph"]):
            self.assertTrue(nx.is_isomorphic(G, version))
            G.add_edge(4, 1)
            self.assertFalse(nx.is_isomorphic(G, version))


class Choice(WithNetworkx):
    def test_nothing_is_loaded_unless_somebody_asks(self) -> None:
        program = (
            "import sys, networkx as nx; G = nx.path_graph(4); nx.pagerank_ = None; nx.shortest_path(G, 0, 3);"
            "print(sorted(m for m in sys.modules if 'chronograph' in m));"
            "print(nx.shortest_path(G, 0, 3, backend='chronograph'), 'chronograph._native' in sys.modules)"
        )
        env = {key: value for key, value in os.environ.items() if not key.startswith("NETWORKX_")}
        done = subprocess.run([sys.executable, *isolated(), "-c", program], capture_output=True, text=True, env=env)
        self.assertEqual(done.stdout.splitlines(), ["['_chronograph_networkx']", "[0, 1, 2, 3] True"], done.stderr)

    def test_a_preferred_backend_answers_and_leaves_the_rest_to_networkx(self) -> None:
        G = nx.gnp_random_graph(30, 0.2, seed=1)
        ran = []
        original = backend().can_run

        def can_run(name: str, args: Any, kwargs: Any) -> Any:
            answer = original(name, args, kwargs)
            ran.append((name, answer))
            return answer

        asked = mock.patch.object(type(backend()), "can_run", staticmethod(can_run))
        with asked, nx.config(backend_priority=["chronograph"]):
            self.assertEqual(nx.triangles(G), by_networkx(nx.triangles, G))
            weight = {"weight": lambda u, v, d: 2}
            self.assertEqual(nx.dijkstra_path_length(G, 0, 9, **weight), 2 * nx.shortest_path_length(G, 0, 9))
            self.assertEqual(nx.flow_hierarchy(nx.DiGraph([(1, 2)])), 1.0)
        self.assertIn(("triangles", True), ran)
        self.assertIn(("dijkstra_path_length", "weight: a function for the weights can only be asked in Python"), ran)
        self.assertNotIn("flow_hierarchy", dict(ran))

    def test_what_is_not_worth_a_conversion_stays_with_networkx(self) -> None:
        def runs(name: str, G: Any, *args: Any, **kwargs: Any) -> bool:
            return backend().should_run(name, (G, *args), kwargs) is True

        small, large = nx.path_graph(50), nx.path_graph(600)
        given = dict.fromkeys(large, 3)
        # Whether it is worth it for the small graph, for the large one, and once that has been converted.
        cases: list[tuple[tuple[bool, bool, bool], str, tuple[Any, ...], dict[str, Any]]] = [
            ((True, True, True), "betweenness_centrality", (), {}),
            ((True, True, True), "closeness_centrality", (), {}),
            ((True, True, True), "shortest_path_length", (), {}),
            ((True, True, True), "jaccard_coefficient", (), {}),
            ((True, True, True), "diameter", (), {}),
            ((True, True, True), "single_source_dijkstra_path", (0,), {}),
            ((False, True, True), "connected_components", (), {}),
            ((False, True, True), "shortest_path_length", (0,), {}),
            ((False, True, True), "shortest_path_length", (0, 9), {"weight": "weight"}),
            ((False, True, True), "closeness_centrality", (), {"u": 0}),
            ((False, True, True), "eccentricity", (0,), {}),
            ((False, False, True), "has_path", (0, 9), {}),
            ((False, False, True), "shortest_path_length", (0, 9), {}),
            ((False, False, True), "shortest_path", (0, 9), {"weight": "weight"}),
            ((False, False, True), "bfs_edges", (0,), {"depth_limit": 2}),
            ((False, False, True), "single_source_dijkstra_path", (0,), {"cutoff": 2}),
            ((False, False, True), "all_simple_paths", (0, 9), {"cutoff": 2}),
            ((True, True, True), "all_simple_paths", (0, 9), {"cutoff": 20}),
            ((False, False, True), "conductance", ([0, 1], [2]), {}),
            ((True, True, True), "conductance", ([0, 1],), {}),
            ((True, True, True), "node_connectivity", (), {}),
            ((False, False, False), "is_empty", (), {}),
            ((False, False, False), "clustering", ([1],), {}),
            ((False, False, False), "clustering", (), {"nodes": [1]}),
            ((False, False, False), "jaccard_coefficient", ([(0, 1)],), {}),
            ((False, False, False), "diameter", (given,), {}),
            ((False, False, False), "closeness_centrality", (), {"sp": given}),
        ]
        for expected, name, args, kwargs in cases:
            if name not in vars(backend()):
                continue  # NetworkX 3.6 does not get all of them.
            found = [runs(name, small, *args, **kwargs)]
            for converted in (False, True):
                large.__networkx_cache__.clear()
                if converted:
                    native(nx.pagerank, large)
                found.append(runs(name, large, *args, **kwargs))
            self.assertEqual(tuple(found), expected, (name, args, kwargs))
        self.assertTrue(runs("is_isomorphic", large, large.copy()))
        self.assertFalse(runs("is_isomorphic", large, small))
        # The other way round it is the version that would have to be converted.
        version = cg.from_edges([("a", "b")], directed=False)
        self.assertTrue(runs("faster_could_be_isomorphic", version, small))
        self.assertTrue(runs("faster_could_be_isomorphic", small, version))
        with mock.patch("chronograph._networkx._worth._HAS_ARRAYS", True):
            self.assertFalse(runs("kemeny_constant", large))
        with mock.patch("chronograph._networkx._worth._HAS_ARRAYS", False):
            self.assertTrue(runs("kemeny_constant", large))

    def test_networkx_converts_only_what_is_worth_it(self) -> None:
        with nx.config(backend_priority=["chronograph"]):
            for nodes, function, converted in (
                (50, nx.number_connected_components, False),
                (600, nx.number_connected_components, True),
                (600, nx.number_of_isolates, False),
                (50, nx.betweenness_centrality, True),
            ):
                G = nx.path_graph(nodes)
                self.assertEqual(function(G), by_networkx(function, G))
                self.assertEqual(bool(G.__networkx_cache__.get("backends")), converted, f"{function} {nodes}")

    def test_the_measured_functions_are_offered(self) -> None:
        import _chronograph_networkx as info
        from chronograph._networkx import _worth

        groups = [_worth.QUICKER, _worth.LIGHT, _worth.SEARCHES, _worth.LONG_SEARCHES, _worth.ARRAYS]
        self.assertEqual(sum(map(len, groups)), len(set().union(*groups)))
        self.assertEqual(set().union(*groups) - set(info.functions("3.7")), set())

    def test_a_chosen_backend_says_that_it_cannot(self) -> None:
        with self.assertRaises(NotImplementedError):
            native(nx.dijkstra_path, nx.path_graph(3), 0, 2, weight=lambda u, v, d: 1)
        with self.assertRaises(NotImplementedError):
            native(nx.flow_hierarchy, nx.DiGraph([(1, 2)]))


def isolated() -> list[str]:
    """How another process finds the same package: a development build comes by PYTHONPATH, which ``-I`` ignores."""
    return ["-I"] if sys.flags.isolated else []


#: Runs functions on long paths in a thread with little stack. One that called itself for every node would end the
#: process.
LONG_PATHS = """
import threading
import networkx as nx
n = 100_000
D = nx.path_graph(n, create_using=nx.DiGraph)
forward = nx.dfs_edges, nx.dfs_labeled_edges, nx.dfs_postorder_nodes, nx.edge_dfs, nx.bfs_edges, nx.descendants
along = "strongly_connected_components kosaraju_strongly_connected_components topological_sort dag_longest_path"
whole = "biconnected_components articulation_points bridges cycle_basis is_tree eulerian_path is_planar is_chordal"
def run():
    for graph, names in ((nx.path_graph(n), whole), (D, along)):
        for name in names.split():
            found = getattr(nx, name)(graph, backend="chronograph")
            print(name, len(list(found)) if hasattr(found, "__iter__") else found)
    for function in forward:
        print(function.__name__, len(list(function(D, 0, backend="chronograph"))))
    ring = nx.cycle_graph(n, create_using=nx.DiGraph)
    print("simple_cycles", [len(cycle) for cycle in nx.simple_cycles(ring, backend="chronograph")])
threading.stack_size(256 * 1024)
thread = threading.Thread(target=run)
nx.config.warnings_to_ignore.add("cache")
thread.start()
thread.join()
"""


class Calls(WithNetworkx):
    def test_a_long_path_needs_no_deep_stack(self) -> None:
        env = {key: value for key, value in os.environ.items() if not key.startswith("NETWORKX_")}
        done = subprocess.run([sys.executable, *isolated(), "-c", LONG_PATHS], capture_output=True, text=True, env=env)
        found = dict(line.split(" ", 1) for line in done.stdout.splitlines())
        nodes, edges = "100000", "99999"
        expected = dict.fromkeys(["biconnected_components", "bridges", "eulerian_path", "edge_dfs"], edges)
        expected |= dict.fromkeys(["dfs_edges", "bfs_edges", "descendants"], edges)
        expected |= dict.fromkeys(["strongly_connected_components", "kosaraju_strongly_connected_components"], nodes)
        expected |= dict.fromkeys(["topological_sort", "dag_longest_path", "dfs_postorder_nodes"], nodes)
        expected |= {"articulation_points": "99998", "dfs_labeled_edges": "200000", "cycle_basis": "0"}
        expected |= dict.fromkeys(["is_tree", "is_planar", "is_chordal"], "True") | {"simple_cycles": "[100000]"}
        self.assertEqual((found, done.returncode), (expected, 0), done.stderr[-2000:])

    def test_a_long_call_ends_in_time_and_leaves_nothing_behind(self) -> None:
        G = nx.gnp_random_graph(400, 0.5, seed=2)
        expected = native(nx.number_connected_components, G)
        for function in (nx.betweenness_centrality, nx.edge_betweenness_centrality, nx.all_pairs_node_connectivity):
            with self.subTest(function.__name__):
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.02):
                    native(function, G)
                self.assertEqual(native(nx.number_connected_components, G), expected)

    def test_endless_iterators_give_their_first_items_at_once(self) -> None:
        K = nx.complete_graph(60)
        self.assertEqual(len(next(native(nx.find_cliques, K))), 60)
        self.assertEqual(len(list(itertools.islice(native(nx.simple_cycles, K), 500))), 500)
        self.assertEqual(len(list(itertools.islice(native(nx.all_simple_paths, K, 0, 1), 500))), 500)
        empty = nx.create_empty_copy(nx.DiGraph(K))
        self.assertEqual(len(list(itertools.islice(native(nx.all_topological_sorts, empty), 500))), 500)

    def test_an_iterator_that_was_interrupted_has_ended(self) -> None:
        G = nx.complete_multipartite_graph(*[2] * 6)
        cases: list[tuple[Any, ...]] = [
            (nx.find_cliques_recursive, G),
            (nx.find_cliques, G),
            (nx.simple_cycles, G),
            (nx.all_simple_paths, G, 0, 1),
            (nx.all_shortest_paths, G, 0, 1),
            (nx.shortest_simple_paths, G, 0, 1),
            (nx.all_topological_sorts, nx.create_empty_copy(nx.DiGraph(G))),
        ]
        for function, *args in cases:
            with self.subTest(function.__name__):
                items = native(function, *args)
                next(items)
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                    next(items)
                self.assertEqual(list(items), [])

    def test_many_edges_of_one_node_take_no_longer_than_as_many_others(self) -> None:
        def took(function: Any, G: Any, **kwargs: Any) -> float:
            native(nx.is_empty, G)
            native(nx.dijkstra_path_length, G, 0, 1)
            start = time.perf_counter()
            collections.deque(native(function, G, **kwargs), maxlen=0)
            return time.perf_counter() - start

        path, star = (nx.MultiGraph(make(100_000)) for make in (nx.path_graph, nx.star_graph))
        self.assertLess(took(nx.bridges, star), 0.5 + 10 * took(nx.bridges, path))
        few, many = (nx.MultiGraph([(0, 1)] * count) for count in (4_000, 40_000))
        between, weight = nx.edge_betweenness_centrality, {"weight": "weight"}
        self.assertLess(took(between, many, **weight), 0.5 + 30 * took(between, few, **weight))

    def test_a_search_that_stays_near_costs_the_same_in_a_large_graph(self) -> None:
        def took(function: Any, G: Any) -> float:
            items = native(function, G, cutoff=1)
            next(items)
            start = time.perf_counter()
            self.assertEqual(len(list(itertools.islice(items, 300))), 300)
            return time.perf_counter() - start

        small, large = nx.path_graph(1_000), nx.path_graph(200_000)
        for function in (nx.all_pairs_shortest_path, nx.all_pairs_dijkstra, nx.all_pairs_dijkstra_path_length):
            with self.subTest(function.__name__):
                least = min(took(function, large) for _ in range(3))
                self.assertLess(least, 0.03 + 10 * took(function, small))

    def test_an_error_of_the_heuristic_is_the_error_of_the_call(self) -> None:
        def heuristic(u: Any, v: Any) -> int:
            raise LookupError("no estimate")

        with self.assertRaisesRegex(LookupError, "no estimate"):
            native(nx.astar_path, nx.path_graph(9), 0, 8, heuristic)

    def test_threads_share_a_graph_and_a_version(self) -> None:
        G = nx.gnp_random_graph(60, 0.1, seed=5, directed=True)
        nx.set_edge_attributes(G, {edge: 1 + i % 7 for i, edge in enumerate(G.edges)}, "weight")
        version = cg.from_networkx(G, node_id=str)
        expected: list[Any] = [
            by_networkx(nx.betweenness_centrality, G, weight="weight"),
            dict(by_networkx(nx.all_pairs_dijkstra_path_length, G)),
            sorted(map(len, by_networkx(nx.strongly_connected_components, G))),
        ]
        errors: list[BaseException] = []
        start = threading.Barrier(6)

        def work(number: int) -> None:
            try:
                start.wait()
                for i in range(6):
                    graph: Any = version if (number + i) % 2 else G
                    names = (lambda node: str(node)) if graph is version else (lambda node: node)
                    between = native(nx.betweenness_centrality, graph, weight="weight")
                    for node, value in expected[0].items():
                        assert math.isclose(between[names(node)], value, abs_tol=1e-9)
                    lengths = dict(native(nx.all_pairs_dijkstra_path_length, graph))
                    assert lengths[names(0)][names(1)] == expected[1][0][1]
                    parts = native(nx.strongly_connected_components, graph)
                    assert sorted(map(len, parts)) == expected[2]
            except BaseException as err:
                errors.append(err)

        threads = [threading.Thread(target=work, args=(number,)) for number in range(6)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(errors, [])


if __name__ == "__main__":
    unittest.main()
