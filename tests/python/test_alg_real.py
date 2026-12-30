"""Fractional and negative edge costs read from an attribute, against NetworkX.

Costs are multiples of 1/8 with small magnitudes, so every floating-point sum is exact and the
distances of chronograph and NetworkX can be compared with ``==``. Edges without the cost
attribute keep the integer weight 1, which is NetworkX's default for a missing weight.
"""

from __future__ import annotations

import itertools
import math
import random
import unittest
from collections.abc import Sequence
from typing import Any

import chronograph as cg
from _oracle import OracleCase, names, needs_networkx, nx
from chronograph import algorithms as alg


def cost_pair(seed: int, n: int, m: int, *, directed: bool, negative: bool) -> tuple[cg.Snapshot, Any]:
    """The same graph as a snapshot (int weight 1, float ``cost`` attribute) and in NetworkX."""
    rng = random.Random(seed)
    g = nx.DiGraph() if directed else nx.Graph()
    g.add_nodes_from(names(n))
    for _ in range(m):
        u, v = rng.choice(names(n)), rng.choice(names(n))
        if g.has_edge(u, v):
            continue
        if rng.random() < 0.2:
            g.add_edge(u, v)
        else:
            low = -8 if negative else 0
            g.add_edge(u, v, cost=rng.randint(low, 24) / 8)
    return cg.from_networkx(g, weight=None, attributes=True), g


def path_cost(g: Any, path: list[str]) -> float:
    total = 0.0
    for u, v in itertools.pairwise(path):
        assert g.has_edge(u, v), (u, v)
        total += g[u][v].get("cost", 1)
    return total


@needs_networkx
class RealCosts(OracleCase):
    def test_all_pairs_source_blocks(self) -> None:
        for seed in range(12):
            s, g = cost_pair(seed, 10, 20, directed=seed % 2 == 0, negative=False)
            block = ["n09", "n02", "n09"]
            want = {u: nx.single_source_dijkstra_path_length(g, u, weight="cost") for u in block}
            self.assertEqual(alg.all_pairs_bellman_ford_path_length(s, weight="cost", sources=block), want)
            near = alg.all_pairs_dijkstra_path_length(s, weight="cost", cutoff=1.5, sources=iter(block))
            self.assertEqual(list(near), ["n02", "n09"])
            self.assertEqual(near, {u: {v: d for v, d in row.items() if d <= 1.5} for u, row in want.items()})
            paths = alg.johnson(s, weight="cost")
            self.assertEqual(alg.johnson(s, weight="cost", sources=block), {u: paths[u] for u in block})
            hops = {u: dict(nx.single_source_shortest_path_length(g, u, cutoff=2)) for u in block}
            self.assertEqual(alg.all_pairs_shortest_path_length(s, weighted=False, cutoff=2, sources=block), hops)
            paths = alg.all_pairs_shortest_path(s, weighted=False, cutoff=2)
            self.assertEqual(
                alg.all_pairs_shortest_path(s, weighted=False, cutoff=2, sources=block), {u: paths[u] for u in block}
            )
        self.assertEqual(alg.all_pairs_shortest_path(s, sources=[]), {})
        with self.assertRaises(cg.NodeNotFoundError):
            alg.johnson(s, sources=["missing"])
        with self.assertRaises(TypeError):
            alg.all_pairs_dijkstra_path_length(s, sources="n02")

    def test_dijkstra_family_matches_networkx(self) -> None:
        for seed in range(30):
            directed = seed % 2 == 0
            snap, g = cost_pair(seed, 12, 30, directed=directed, negative=False)
            with self.subTest(seed=seed):
                for s in names(12)[:4]:
                    want = nx.single_source_dijkstra_path_length(g, s, weight="cost")
                    self.assertEqual(alg.single_source_dijkstra_path_length(snap, s, weight="cost"), want)
                    dist, paths = alg.single_source_dijkstra(snap, s, weight="cost")
                    self.assertEqual(dist, want)
                    for v, path in paths.items():
                        self.assertEqual(path_cost(g, path), want[v])
                    near = alg.single_source_dijkstra_path_length(snap, s, weight="cost", cutoff=1.5)
                    self.assertEqual(near, nx.single_source_dijkstra_path_length(g, s, cutoff=1.5, weight="cost"))
                    for t in names(12)[-3:]:
                        expected = want.get(t)
                        self.assertEqual(alg.dijkstra_path_length(snap, s, t, weight="cost"), expected)
                        found = alg.dijkstra_path(snap, s, t, weight="cost")
                        self.assertEqual(found is None, expected is None)
                        if found is not None:
                            self.assertEqual(path_cost(g, found), expected)
                all_pairs = dict(nx.all_pairs_dijkstra_path_length(g, weight="cost"))
                self.assertEqual(alg.all_pairs_dijkstra_path_length(snap, weight="cost"), all_pairs)
                multi = nx.multi_source_dijkstra_path_length(g, {"n00", "n05"}, weight="cost")
                self.assertEqual(alg.multi_source_dijkstra_path_length(snap, ["n00", "n05"], weight="cost"), multi)

    def test_bellman_ford_family_matches_networkx(self) -> None:
        negative_seen = clean_seen = 0
        for seed in range(60):
            directed = seed % 3 != 0
            snap, g = cost_pair(100 + seed, 9, 16, directed=directed, negative=True)
            has_cycle = nx.negative_edge_cycle(g, weight="cost")
            with self.subTest(seed=seed, directed=directed):
                self.assertEqual(alg.negative_edge_cycle(snap, weight="cost"), has_cycle)
                for s in names(9)[:3]:
                    try:
                        want = nx.single_source_bellman_ford_path_length(g, s, weight="cost")
                    except nx.NetworkXUnbounded:
                        with self.assertRaises(cg.NegativeCycleError) as caught:
                            alg.single_source_bellman_ford(snap, s, weight="cost")
                        self.assertLess(path_cost(g, caught.exception.cycle), 0)
                        cycle = alg.find_negative_cycle(snap, s, weight="cost")
                        assert cycle is not None
                        self.assertEqual(cycle[0], cycle[-1])
                        self.assertEqual(cycle[0], min(cycle))
                        self.assertLess(path_cost(g, cycle), 0)
                        self.assertTrue(nx.has_path(g, s, cycle[0]))
                        continue
                    self.assertIsNone(alg.find_negative_cycle(snap, s, weight="cost"))
                    self.assertEqual(alg.single_source_bellman_ford_path_length(snap, s, weight="cost"), dict(want))
                    dist, paths = alg.single_source_bellman_ford(snap, s, weight="cost")
                    self.assertEqual(dist, dict(want))
                    for v, path in paths.items():
                        self.assertEqual(path_cost(g, path), want[v])
                    t = names(9)[-1]
                    self.assertEqual(alg.bellman_ford_path_length(snap, s, t, weight="cost"), want.get(t))
                if has_cycle:
                    negative_seen += 1
                    with self.assertRaises(cg.NegativeCycleError):
                        alg.johnson(snap, weight="cost")
                    with self.assertRaises(cg.NegativeCycleError):
                        alg.all_pairs_bellman_ford_path_length(snap, weight="cost")
                else:
                    clean_seen += 1
                    want_all = dict(nx.all_pairs_bellman_ford_path_length(g, weight="cost"))
                    self.assertEqual(alg.all_pairs_bellman_ford_path_length(snap, weight="cost"), want_all)
                    paths_all = alg.johnson(snap, weight="cost")
                    self.assertEqual(
                        {s: set(p) for s, p in paths_all.items()}, {s: set(d) for s, d in want_all.items()}
                    )
                    for s, targets in paths_all.items():
                        for t, path in targets.items():
                            self.assertEqual(path_cost(g, path), want_all[s][t])
        self.assertGreater(negative_seen, 5)
        self.assertGreater(clean_seen, 5)

    def test_large_integer_costs_match_networkx(self) -> None:
        # Costs are Python ints in NetworkX, so its sums are exact, also beyond 2**53, where
        # floats skip integers. Rounded costs once hid negative cycles and invented others.
        big = 2**53
        costs = [big, big + 1, big + 2, -big, -big - 1, 2**63 - 1, 1 - 2**63, -(2**63), 1, -1, 0]
        rng = random.Random(287)
        negative = 0
        for case in range(120):
            directed = case % 4 != 0
            g = nx.DiGraph() if directed else nx.Graph()
            ids = names(5)
            g.add_nodes_from(ids)
            for _ in range(rng.randint(3, 9)):
                u, v = rng.sample(ids, 2)
                if not g.has_edge(u, v):
                    g.add_edge(u, v, cost=rng.choice(costs if directed else [abs(c) - 1 for c in costs if c]))
            if case % 3:
                # A fraction elsewhere once made Dijkstra's algorithm add floats everywhere.
                g.add_edge("x", "y", cost=0.5)
            s = cg.from_networkx(g, weight=None, attributes=True)
            with self.subTest(case=case):
                has_cycle = nx.negative_edge_cycle(g, weight="cost")
                self.assertEqual(alg.negative_edge_cycle(s, weight="cost"), has_cycle)
                negative += has_cycle
                if has_cycle:
                    with self.assertRaises(cg.NegativeCycleError) as caught:
                        alg.johnson(s, weight="cost")
                    cycle = caught.exception.cycle
                    self.assertLess(sum(g[u][v]["cost"] for u, v in itertools.pairwise(cycle)), 0)
                    continue
                for u in ids:
                    want = nx.single_source_bellman_ford_path_length(g, u, weight="cost")
                    want = {v: float(d) for v, d in want.items()}
                    self.assertEqual(alg.single_source_bellman_ford_path_length(s, u, weight="cost"), want)
                    if all(c >= 0 for _, _, c in g.edges(data="cost")):
                        self.assertEqual(alg.single_source_dijkstra_path_length(s, u, weight="cost"), want)
                    for v, path in alg.johnson(s, weight="cost")[u].items():
                        self.assertEqual(float(sum(g[a][b]["cost"] for a, b in itertools.pairwise(path))), want[v])
        self.assertTrue(20 < negative < 100, negative)

    def test_sources_are_reached_whatever_the_cutoff(self) -> None:
        arcs = [("a", "b", 0), ("b", "c", 1)]
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edges(arcs)
        s, other = g.commit(), nx.DiGraph()
        other.add_weighted_edges_from(arcs)
        for cutoff in (-1, -0.5, -math.inf, -(2**70), 0, 0.0, 1):
            with self.subTest(cutoff=cutoff):
                self.assertEqual(
                    alg.single_source_dijkstra(s, "a", cutoff=cutoff),
                    nx.single_source_dijkstra(other, "a", cutoff=cutoff),
                )
                self.assertEqual(
                    alg.multi_source_dijkstra_path_length(s, ["a", "c"], cutoff=cutoff),
                    nx.multi_source_dijkstra_path_length(other, {"a", "c"}, cutoff=cutoff),
                )
                self.assertEqual(
                    alg.all_pairs_dijkstra_path_length(s, cutoff=cutoff),
                    dict(nx.all_pairs_dijkstra_path_length(other, cutoff=cutoff)),
                )

    def test_spanning_edges_match_networkx(self) -> None:
        for seed in range(25):
            snap, g = cost_pair(300 + seed, 10, 22, directed=False, negative=True)
            for maximum in (False, True):
                with self.subTest(seed=seed, maximum=maximum):
                    edges = (alg.maximum_spanning_edges if maximum else alg.minimum_spanning_edges)(snap, weight="cost")
                    tree = (nx.maximum_spanning_tree if maximum else nx.minimum_spanning_tree)(g, weight="cost")
                    self.assertEqual(sum(c for _, _, c in edges), tree.size(weight="cost"))
                    self.assertEqual(len(edges), tree.number_of_edges())
                    self.assertTrue(all(u <= v for u, v, _ in edges))
        with self.assertRaises(cg.GraphKindError):
            alg.minimum_spanning_edges(cg.Graph().commit(), weight="cost")


def chain(costs: Sequence[float]) -> cg.Snapshot:
    """The directed path ``000 -> 001 -> ...`` with these costs."""
    g = cg.Graph(directed=True)
    ids = [f"{i:03}" for i in range(len(costs) + 1)]
    g.add_nodes(ids)
    for u, v, cost in zip(ids, ids[1:], costs, strict=False):
        g.add_edge(u, v, 1, {"weight": cost})
    return g.commit()


class SignedZeros(unittest.TestCase):
    def test_spanning_edges_do_not_show_the_order_of_parallel_edges(self) -> None:
        for keys, forest in itertools.product(("xy", "yx"), (alg.minimum_spanning_edges, alg.maximum_spanning_edges)):
            g = cg.Graph(directed=False, multigraph=True)
            g.add_nodes(["a", "b"])
            for key, weight in zip(keys, (-0.0, 0.0), strict=True):
                g.add_parallel_edge("a", "b", 1, {"weight": weight}, key=key)
            ((_, _, weight),) = forest(g.commit())
            with self.subTest(forest.__name__, keys=keys):
                self.assertEqual(math.copysign(1.0, weight), 1.0)


class LargeCosts(unittest.TestCase):
    def test_integer_cutoffs_are_exact(self) -> None:
        for cost in (2**53, 2**53 + 1, 2**53 + 4, 2**60 + 129, 2**64 - 1):
            g = cg.Graph(directed=True)
            g.add_nodes(["a", "b", "c"])
            g.add_edges([("a", "b", cost), ("b", "c", 1)])
            s = g.commit()
            for cutoff in (cost + d for d in range(-3, 4)):
                with self.subTest(cost=cost, cutoff=cutoff):
                    want = alg.single_source_shortest_path_length(s, "a", cutoff=cutoff)
                    self.assertEqual(want.keys(), {"a"} | {v for v, d in (("b", cost), ("c", cost + 1)) if d <= cutoff})
                    rounded = {v: float(d) for v, d in want.items()}
                    self.assertEqual(alg.single_source_dijkstra_path_length(s, "a", cutoff=cutoff), rounded)
                    dist, paths = alg.single_source_dijkstra(s, "a", cutoff=cutoff)
                    self.assertEqual((dist, paths.keys()), (rounded, rounded.keys()))
                    self.assertEqual(alg.multi_source_dijkstra_path_length(s, ["a"], cutoff=cutoff), rounded)
                    self.assertEqual(
                        alg.all_pairs_dijkstra_path_length(s, cutoff=cutoff),
                        {"a": rounded, "b": {"b": 0.0, "c": 1.0}, "c": {"c": 0.0}},
                    )
        # Units of 1/2 and of 2**70, and a float, which stays what it is.
        cases: tuple[tuple[list[float], float, int], ...] = (
            ([2**53 + 1, 0.5], 2**53 + 1, 2),
            ([2**53 + 1, 0.5], 2**53 + 2, 3),
            ([2.0**70, 2.0**70], 2**70 - 1, 1),
            ([2.0**70, 2.0**70], 2**71 - 1, 2),
            ([2.0**70, 2.0**70], 2**71 + 1, 3),
            ([2**53 + 4], float(2**53 + 3), 2),
            ([0.5, 0.5], 1, 3),
        )
        for costs, limit, reached in cases:
            with self.subTest(costs=costs, cutoff=limit):
                got = alg.single_source_dijkstra_path_length(chain(costs), "000", cutoff=limit)
                self.assertEqual(len(got), reached)

    def test_numbers_of_other_types_as_cutoffs(self) -> None:
        class Refusing:
            """As NumPy's arrays that hold one float."""

            def __index__(self) -> int:
                raise TypeError("only integers")

            def __float__(self) -> float:
                return 1.5

        class Both:
            """As NumPy's integers."""

            def __index__(self) -> int:
                return 2**53 + 3

            def __float__(self) -> float:
                return float(2**53 + 3)

        s = chain([1.5, 2**53 + 4])
        self.assertEqual(len(alg.single_source_dijkstra_path_length(s, "000", cutoff=Refusing())), 2)
        self.assertEqual(len(alg.single_source_dijkstra_path_length(s, "001", cutoff=Both())), 1)
        with self.assertRaises(TypeError):
            alg.single_source_dijkstra_path_length(s, "000", cutoff=True)

    def test_whole_costs_of_any_size_add_up_exactly(self) -> None:
        for power in (52, 63, 64, 65, 120, 1022):
            x = 2.0**power
            for costs in ([x, 1, -x], [x, x, 1, -x, -x], [-x, 3.0, -1, x], [x, 1, 1, 1, x / 2**52]):
                s = chain(costs)
                sums = [float(sum(map(int, costs[:i]))) for i in range(len(costs) + 1)]
                want = {f"{i:03}": d for i, d in enumerate(sums)}
                with self.subTest(power=power, costs=costs):
                    self.assertEqual(alg.bellman_ford_path_length(s, "000", f"{len(costs):03}"), sums[-1])
                    self.assertEqual(alg.single_source_bellman_ford(s, "000")[0], want)
                    self.assertEqual(alg.all_pairs_bellman_ford_path_length(s)["000"], want)
                    if min(costs) >= 0:
                        self.assertEqual(alg.single_source_dijkstra_path_length(s, "000"), want)
        # Only the sum of all three is a float.
        s = chain([2.0**1023, 2.0**1023, -(2.0**1023)])
        self.assertEqual(alg.bellman_ford_path_length(s, "000", "003"), 2.0**1023)
        with self.assertRaises(cg.LimitExceededError):
            alg.bellman_ford_path_length(s, "000", "002")

    def test_paths_from_a_chain_hold_as_many_ids_as_documented(self) -> None:
        for n in (1, 2, 7, 30):
            s = chain([0.5] * (n - 1))
            for table in (alg.single_source_dijkstra(s, "000")[1], alg.single_source_bellman_ford(s, "000")[1]):
                self.assertEqual(sum(map(len, table.values())), n * (n + 1) // 2)
            rows = alg.johnson(s).values()
            self.assertEqual(sum(len(p) for row in rows for p in row.values()), n * (n + 1) * (n + 2) // 6)


class RealCostErrors(unittest.TestCase):
    def test_the_first_invalid_cost_in_id_order_is_reported(self) -> None:
        bad: list[tuple[str, str, Any]] = [("c", "b", "x"), ("b", "a", False), ("b", "b", "y"), ("b", "a", "z")]
        for directed, multigraph in itertools.product((False, True), repeat=2):
            edges = bad if multigraph else bad[:3]
            first = '("b", "a")' if directed else '("a", "b")'
            value = '"z"' if multigraph else "false"
            messages = set()
            for ids, order in itertools.product(itertools.permutations("abc"), itertools.permutations(edges)):
                g = cg.Graph(directed=directed, multigraph=multigraph)
                g.add_nodes(ids)
                for u, v, cost in order:
                    add = g.add_parallel_edge if multigraph else g.add_edge
                    add(u, v, 1, {"weight": cost})
                s = g.commit()
                for snap in (s, cg.Snapshot.from_bytes(s.to_bytes())):
                    with self.assertRaises(cg.InvalidValueError) as caught:
                        alg.dijkstra_path_length(snap, "a", "a")
                    messages.add(str(caught.exception))
            with self.subTest(directed=directed, multigraph=multigraph):
                self.assertEqual(len(messages), 1, messages)
                message = messages.pop()
                self.assertTrue(message.startswith(f"invalid argument: edge {first}: "), message)
                self.assertTrue(message.endswith(f"got {value}"), message)

    def snapshot(self) -> cg.Snapshot:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edge("a", "b", 4, {"cost": 0.5})
        g.add_edge("b", "c", 1, {"cost": -0.25})
        return g.commit("costs")

    def test_negative_costs_need_bellman_ford(self) -> None:
        s = self.snapshot()
        with self.assertRaises(cg.InvalidValueError) as caught:
            alg.dijkstra_path_length(s, "a", "c", weight="cost")
        self.assertIn("Bellman", str(caught.exception))
        self.assertEqual(alg.bellman_ford_path_length(s, "a", "c", weight="cost"), 0.25)
        self.assertEqual(alg.dijkstra_path_length(s, "a", "c", weight="missing"), 5.0)
        self.assertIsNone(alg.dijkstra_path(s, "c", "a", weight="missing"))

    def test_invalid_costs_and_arguments(self) -> None:
        for bad in (math.nan, -math.inf, "x", True, [1]):
            w = self.snapshot().branch()
            w.set_edge_attr("a", "b", "cost", bad)
            with self.subTest(value=bad), self.assertRaises(cg.InvalidValueError):
                alg.bellman_ford_path(w.commit(), "a", "c", weight="cost")
        w = self.snapshot().branch()
        w.set_edge_attr("b", "c", "cost", math.inf)
        self.assertIsNone(alg.bellman_ford_path(w.commit(), "a", "c", weight="cost"))
        s = self.snapshot()
        with self.assertRaises(cg.NodeNotFoundError):
            alg.single_source_bellman_ford(s, "zz", weight="cost")
        with self.assertRaises(TypeError):
            alg.johnson(s, weight=1)  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            alg.multi_source_dijkstra_path_length(s, [], weight="missing")
        with self.assertRaises(cg.InvalidValueError):
            alg.single_source_dijkstra(s, "a", weight="missing", cutoff=math.nan)

    def test_source_block_skips_unreachable_negative_cycle(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "x", "y"])
        g.add_edge("x", "y", 1, {"cost": -1})
        s = g.commit()
        self.assertEqual(alg.all_pairs_bellman_ford_path_length(s, weight="cost", sources=["a"]), {"a": {"a": 0}})
        with self.assertRaises(cg.NegativeCycleError):
            alg.all_pairs_bellman_ford_path_length(s, weight="cost", sources=["y"])
        with self.assertRaises(cg.NegativeCycleError):
            alg.johnson(s, weight="cost", sources=["a"])

    def test_negative_cycle_error_details(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["x", "y"])
        g.add_edge("y", "x", 1, {"cost": -1})
        s = g.commit("undirected")
        with self.assertRaises(cg.NegativeCycleError) as caught:
            alg.single_source_bellman_ford_path_length(s, "x", weight="cost")
        err = caught.exception
        self.assertEqual(err.cycle, ["x", "y", "x"])
        self.assertEqual(str(err), 'graph has a cycle of negative cost: "x" -> "y" -> "x"')
        self.assertIsInstance(err, ValueError)
        import pickle

        clone = pickle.loads(pickle.dumps(err))
        self.assertEqual((type(clone), clone.args), (type(err), err.args))
        self.assertTrue(alg.negative_edge_cycle(s, weight="cost"))
        self.assertEqual(alg.find_negative_cycle(s, "x", weight="cost"), ["x", "y", "x"])


if __name__ == "__main__":
    unittest.main()
