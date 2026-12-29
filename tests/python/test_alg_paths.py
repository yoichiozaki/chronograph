"""Algorithm library: traversal, shortest paths, distance measures and components, checked
against NetworkX as an independent oracle and against brute force."""

from __future__ import annotations

import itertools
import random
import unittest
from collections.abc import Callable
from typing import Any

import chronograph as cg
from _oracle import OracleCase, build, connected_pair, groups, needs_networkx, nx, nx_weight, path_cost, random_pair
from chronograph import algorithms as alg

SEEDS = range(6)


@needs_networkx
class Traversal(OracleCase):
    def test_breadth_first(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 25, 45, directed=directed, loops=True)
            for src in ("n00", "n07"):
                for limit in (None, 0, 1, 2):
                    with self.subTest(seed=seed, directed=directed, src=src, limit=limit):
                        self.assertEqual(
                            alg.bfs_edges(s, src, depth_limit=limit), list(nx.bfs_edges(g, src, depth_limit=limit))
                        )
                        # NetworkX 3.7 deprecates bfs_predecessors in favor of this form.
                        self.assertEqual(
                            alg.bfs_predecessors(s, src, depth_limit=limit),
                            {t: p for p, t in nx.bfs_edges(g, src, depth_limit=limit)},
                        )
                        self.assertEqual(
                            alg.bfs_successors(s, src, depth_limit=limit),
                            dict(nx.bfs_successors(g, src, depth_limit=limit)),
                        )
                if directed:
                    self.assertEqual(alg.bfs_edges(s, src, reverse=True), list(nx.bfs_edges(g, src, reverse=True)))
                self.assertEqual(alg.bfs_layers(s, src), [sorted(x) for x in nx.bfs_layers(g, src)])
            self.assertEqual(alg.bfs_layers(s, ["n01", "n02"]), [sorted(x) for x in nx.bfs_layers(g, ["n01", "n02"])])

    def test_depth_first(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 25, 40, directed=directed, loops=True)
            for src in (None, "n03"):
                for limit in (None, 0, 1, 3):
                    with self.subTest(seed=seed, directed=directed, src=src, limit=limit):
                        kw: dict[str, Any] = {"source": src, "depth_limit": limit}
                        self.assertEqual(alg.dfs_edges(s, src, depth_limit=limit), list(nx.dfs_edges(g, **kw)))
                        self.assertEqual(
                            alg.dfs_preorder_nodes(s, src, depth_limit=limit), list(nx.dfs_preorder_nodes(g, **kw))
                        )
                        self.assertEqual(
                            alg.dfs_postorder_nodes(s, src, depth_limit=limit), list(nx.dfs_postorder_nodes(g, **kw))
                        )
                        self.assertEqual(alg.dfs_predecessors(s, src, depth_limit=limit), nx.dfs_predecessors(g, **kw))
                        self.assertEqual(alg.dfs_successors(s, src, depth_limit=limit), nx.dfs_successors(g, **kw))

    def test_depth_first_search_always_expands_its_root(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c")])
        for limit in (0, 1):
            self.assertEqual(alg.dfs_edges(s, "a", depth_limit=limit), [("a", "b")])
            self.assertEqual(alg.dfs_preorder_nodes(s, "a", depth_limit=limit), ["a", "b"])
            self.assertEqual(alg.dfs_postorder_nodes(s, "a", depth_limit=limit), ["a"])
        self.assertEqual(alg.bfs_edges(s, "a", depth_limit=0), [])

    def test_reachability(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 20, 25, directed=directed)
            for v in ("n00", "n05", "n19"):
                self.assertEqual(alg.descendants(s, v), sorted(nx.descendants(g, v)))
                self.assertEqual(alg.ancestors(s, v), sorted(nx.ancestors(g, v)))
                for t in ("n01", "n05", "n12"):
                    self.assertEqual(alg.has_path(s, v, t), nx.has_path(g, v, t))
                if not directed:
                    self.assertEqual(alg.node_connected_component(s, v), sorted(nx.node_connected_component(g, v)))

    def test_errors(self) -> None:
        s, _ = random_pair(1, 5, 4, directed=True)
        with self.assertRaises(cg.NodeNotFoundError):
            alg.bfs_edges(s, "zz")
        with self.assertRaises(cg.NodeNotFoundError):
            alg.dfs_edges(s, "zz")
        with self.assertRaises(cg.GraphKindError):
            alg.node_connected_component(s, "n00")
        with self.assertRaises(TypeError):
            alg.bfs_layers(s, [1])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            alg.multi_source_shortest_path_length(s, "n00")
        self.assertEqual(alg.bfs_layers(s, "n00")[0], ["n00"])


@needs_networkx
class ShortestPaths(OracleCase):
    def test_single_pair_and_single_source(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = random_pair(seed, 30, 70, directed=directed)
            w = nx_weight(weighted)
            with self.subTest(seed=seed, directed=directed, weighted=weighted):
                for src in ("n00", "n11"):
                    want = nx.single_source_dijkstra_path_length(g, src, weight=w or (lambda u, v, d: 1))
                    self.assertEqual(alg.single_source_shortest_path_length(s, src, weighted=weighted), want)
                    paths = alg.single_source_shortest_path(s, src, weighted=weighted)
                    self.assertEqual(set(paths), set(want))
                    for t, p in paths.items():
                        self.assertEqual((p[0], p[-1]), (src, t))
                        self.assertEqual(path_cost(g, p, weighted), want[t])
                    for cutoff in (0, 3, 7):
                        got = alg.single_source_shortest_path_length(s, src, weighted=weighted, cutoff=cutoff)
                        self.assertEqual(got, {k: d for k, d in want.items() if d <= cutoff})
                    rev = g.reverse() if directed else g
                    back = nx.single_source_dijkstra_path_length(rev, src, weight=w or (lambda u, v, d: 1))
                    self.assertEqual(alg.single_target_shortest_path_length(s, src, weighted=weighted), back)
                    for dst in ("n01", "n29", src):
                        d = want.get(dst)
                        self.assertEqual(alg.shortest_path_length(s, src, dst, weighted=weighted), d)
                        found = alg.bidirectional_dijkstra(s, src, dst, weighted=weighted)
                        sp = cg.shortest_path(s, src, dst, weighted=weighted)
                        astar = alg.astar_path(s, src, dst, lambda a, b: 0, weighted=weighted)
                        if d is None:
                            self.assertIsNone(found)
                            self.assertIsNone(sp)
                            self.assertIsNone(astar)
                        else:
                            assert found is not None and sp is not None and astar is not None
                            self.assertEqual(found[0], d)
                            self.assertEqual(path_cost(g, found[1], weighted), d)
                            self.assertEqual(path_cost(g, sp, weighted), d)
                            self.assertEqual(path_cost(g, astar, weighted), d)
                            self.assertEqual(alg.astar_path_length(s, src, dst, weighted=weighted), d)

    def test_unweighted_shortest_path_matches_breadth_first_tree(self) -> None:
        s, _ = random_pair(3, 30, 60, directed=False)
        tree = dict(alg.bfs_predecessors(s, "n00"))
        for t in tree:
            p = cg.shortest_path(s, "n00", t, weighted=False)
            assert p is not None
            self.assertEqual(p[-2], tree[t])

    def test_multi_source_and_voronoi(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = random_pair(seed, 30, 50, directed=directed)
            w = nx_weight(weighted) or (lambda u, v, d: 1)
            centers = ["n02", "n09", "n20"]
            want = nx.multi_source_dijkstra_path_length(g, set(centers), weight=w)
            self.assertEqual(alg.multi_source_shortest_path_length(s, centers, weighted=weighted), want)
            self.assertEqual(
                alg.multi_source_shortest_path_length(s, centers, weighted=weighted, cutoff=4),
                {k: d for k, d in want.items() if d <= 4},
            )
            cells, unreachable = alg.voronoi_cells(s, centers, weighted=weighted)
            self.assertEqual(sorted(cells), centers)
            self.assertEqual(unreachable, sorted(set(g) - set(want)))
            self.assertEqual(sorted(itertools.chain(*cells.values())), sorted(want))
            for c, members in cells.items():
                dist = nx.single_source_dijkstra_path_length(g, c, weight=w)
                for v in members:
                    self.assertEqual(dist[v], want[v])

    def test_all_pairs(self) -> None:
        for seed, directed, weighted in itertools.product(range(3), (False, True), (False, True)):
            s, g = random_pair(seed, 18, 35, directed=directed)
            w = nx_weight(weighted)
            want = {u: dict(d) for u, d in nx.all_pairs_dijkstra_path_length(g, weight=w or (lambda a, b, d: 1))}
            self.assertEqual(alg.all_pairs_shortest_path_length(s, weighted=weighted), want)
            self.assertEqual(alg.floyd_warshall(s, weighted=weighted), want)
            cut = alg.all_pairs_shortest_path_length(s, weighted=weighted, cutoff=5)
            self.assertEqual(cut, {u: {v: d for v, d in row.items() if d <= 5} for u, row in want.items()})
            paths = alg.all_pairs_shortest_path(s, weighted=weighted)
            for u, row in paths.items():
                self.assertEqual(set(row), set(want[u]))
                for v, p in row.items():
                    self.assertEqual(path_cost(g, p, weighted), want[u][v])

    def test_all_shortest_paths(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = random_pair(seed, 16, 40, directed=directed, wmax=3)
            w = nx_weight(weighted)
            for src, dst in (("n00", "n07"), ("n03", "n12"), ("n05", "n05")):
                got = alg.all_shortest_paths(s, src, dst, weighted=weighted)
                try:
                    want = sorted(nx.all_shortest_paths(g, src, dst, weight=w))
                except nx.NetworkXNoPath:
                    want = []
                self.assertEqual(got, want)
                for limit in (0, 1, 3):
                    self.assertEqual(alg.all_shortest_paths(s, src, dst, weighted=weighted, limit=limit), got[:limit])

    def test_path_limits(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 9, 18, directed=directed, wmin=0, wmax=2)
            targets = ["n00", "n03", "n08"]
            paths = alg.all_simple_paths(s, "n00", targets, cutoff=5)
            self.assertEqual(paths, list(nx.all_simple_paths(g, "n00", targets, cutoff=5)))
            costs = [(path_cost(g, p, True), p) for p in nx.all_simple_paths(g, "n00", "n08")]
            best = min((c for c, _ in costs), default=None)
            shortest = alg.all_shortest_paths(s, "n00", "n08")
            self.assertEqual(shortest, sorted(p for c, p in costs if c == best))
            for limit in (0, 1, 3, 10):
                self.assertEqual(alg.all_simple_paths(s, "n00", targets, cutoff=5, limit=limit), paths[:limit])
                self.assertEqual(alg.all_shortest_paths(s, "n00", "n08", limit=limit), shortest[:limit])

        # Two choices at each layer give 2**64 shortest paths, all simple.
        layers = [[f"{i}a", f"{i}b"] for i in range(64)]
        levels = [["s"], *layers, ["t"]]
        s = cg.from_edges([(u, v, 1) for a, b in itertools.pairwise(levels) for u in a for v in b], directed=True)
        want = [["s", *p, "t"] for p in itertools.islice(itertools.product(*layers), 10)]
        self.assertEqual(alg.all_simple_paths(s, "s", "t", limit=10), want)
        self.assertEqual(alg.all_shortest_paths(s, "s", "t", limit=10), want)

    def test_k_shortest_paths(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = random_pair(seed, 14, 30, directed=directed, wmax=5)
            w = nx_weight(weighted)
            for src, dst in (("n00", "n09"), ("n04", "n13")):
                got = alg.k_shortest_paths(s, src, dst, 8, weighted=weighted)
                try:
                    want = list(itertools.islice(nx.shortest_simple_paths(g, src, dst, weight=w), 8))
                except nx.NetworkXNoPath:
                    want = []
                self.assertEqual([c for c, _ in got], [path_cost(g, p, weighted) for p in want])
                self.assertEqual(len({tuple(p) for _, p in got}), len(got))
                for c, p in got:
                    self.assertEqual(len(set(p)), len(p))
                    self.assertEqual((p[0], p[-1]), (src, dst))
                    self.assertEqual(path_cost(g, p, weighted), c)
        s, _ = random_pair(0, 6, 8, directed=True)
        self.assertEqual(alg.k_shortest_paths(s, "n00", "n01", 0), [])

    def test_k_shortest_paths_through_arcs_without_cost(self) -> None:
        # Steps of one and two along a line: ties go to the smallest sequence of IDs.
        ids = [f"{i:03}" for i in range(300)]
        s = cg.from_edges([(ids[i], ids[i + step], 0) for step in (1, 2) for i in range(300 - step)])
        want = [(0, ids), (0, [*ids[:-2], ids[-1]]), (0, [*ids[:-3], *ids[-2:]])]
        self.assertEqual(alg.k_shortest_paths(s, ids[0], ids[-1], 3), want)
        for seed, directed in itertools.product(range(12), (False, True)):
            s, g = random_pair(seed, 9, 18, directed=directed, wmin=0, wmax=2)
            got = alg.k_shortest_paths(s, "n00", "n08", 60)
            paths = [(path_cost(g, p, True), p) for p in nx.all_simple_paths(g, "n00", "n08")]
            self.assertEqual([c for c, _ in got], sorted(c for c, _ in paths)[:60])
            self.assertTrue(all((path_cost(g, p, True), p) in paths for _, p in got))
            self.assertEqual(len({tuple(p) for _, p in got}), len(got))

    def test_astar_heuristics(self) -> None:
        grid = nx.grid_2d_graph(6, 6)
        snap, g = build(
            False,
            [f"{x}{y}" for x, y in grid],
            [(f"{a}{b}", f"{c}{d}", 1 + (a * 7 + d) % 3) for (a, b), (c, d) in grid.edges()],
        )
        calls: list[tuple[str, str]] = []

        def manhattan(u: str, t: str) -> int:
            calls.append((u, t))
            return abs(int(u[0]) - int(t[0])) + abs(int(u[1]) - int(t[1]))

        want = nx.shortest_path_length(g, "00", "55", weight="weight")
        self.assertEqual(alg.astar_path_length(snap, "00", "55", manhattan), want)
        self.assertEqual(len(calls), len(set(calls)))
        self.assertTrue(all(t == "55" for _, t in calls))
        with self.assertRaises(ZeroDivisionError):
            alg.astar_path(snap, "00", "55", lambda u, t: 1 // 0)
        with self.assertRaises(cg.InvalidValueError):
            alg.astar_path(snap, "00", "55", lambda u, t: -1)
        with self.assertRaises(TypeError):
            alg.astar_path(snap, "00", "55", lambda u, t: 1.5)  # type: ignore[arg-type, return-value]
        with self.assertRaises(TypeError):
            alg.astar_path(snap, "00", "55", 3)  # type: ignore[arg-type]

    def test_astar_reopens_nodes_under_inconsistent_estimates(self) -> None:
        # Admissible estimates that drop by more than an arc's weight: a node settled with too
        # large a distance is expanded again, and the heuristic is still called once per node.
        rng = random.Random(283)
        for seed, directed in itertools.product(range(20), (False, True)):
            s, g = random_pair(seed, 12, 30, directed=directed)
            rest = nx.single_source_dijkstra_path_length(g.reverse() if directed else g, "n11")
            estimate = {v: rng.randint(0, rest.get(v, 40)) for v in g}
            calls: list[str] = []

            def heuristic(v: str, _: str, table: dict[str, int] = estimate, log: list[str] = calls) -> int:
                log.append(v)
                return table[v]

            def of_numpy(v: str, target: str, plain: Callable[[str, str], int] = heuristic) -> Any:
                class Index:  # stands for an int, as NumPy's integers do
                    def __index__(self) -> int:
                        return estimated

                estimated = plain(v, target)
                return Index()

            for v in ("n00", "n05"):
                calls.clear()
                path = alg.astar_path(s, v, "n11", of_numpy)
                asked = calls.copy()
                calls.clear()
                self.assertEqual((alg.astar_path(s, v, "n11", heuristic), calls), (path, asked))
                if path is None:
                    self.assertNotIn(v, rest)
                else:
                    self.assertEqual(path_cost(g, path, True), rest[v])
                self.assertEqual(len(calls), len(set(calls)))


class HeuristicValues(unittest.TestCase):
    def test_huge_heuristic_values_keep_their_error_classes(self) -> None:
        # More digits than Python converts to str by default (4300): the message must not.
        s = cg.from_edges([("a", "b", 1)])

        def constant(value: int) -> Callable[[str, str], int]:
            return lambda u, t: value

        below = "got an int below -2**127"
        cases = [(-1, "got -1"), (-(2**127), f"got {-(2**127)}"), (-(2**127) - 1, below), (-(10**5000), below)]
        for astar in (alg.astar_path, alg.astar_path_length):
            for value, got in cases:
                with self.subTest(astar=astar.__name__, bits=value.bit_length()):
                    with self.assertRaises(cg.InvalidValueError) as caught:
                        astar(s, "a", "b", constant(value))
                    self.assertTrue(str(caught.exception).endswith(got), caught.exception)
            with self.assertRaises(cg.LimitExceededError):
                astar(s, "a", "b", constant(10**5000))


@needs_networkx
class DistanceMeasures(OracleCase):
    def test_connected_measures(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = connected_pair(seed, 22, 18, directed=directed)
            w = nx_weight(weighted)
            with self.subTest(seed=seed, directed=directed, weighted=weighted):
                ecc = nx.eccentricity(g, weight=w)
                self.assertEqual(alg.eccentricity(s, weighted=weighted), ecc)
                self.assertEqual(alg.eccentricity(s, "n03", weighted=weighted), ecc["n03"])
                self.assertEqual(alg.diameter(s, weighted=weighted), nx.diameter(g, weight=w))
                self.assertEqual(alg.radius(s, weighted=weighted), nx.radius(g, weight=w))
                self.assertEqual(alg.center(s, weighted=weighted), sorted(nx.center(g, weight=w)))
                self.assertEqual(alg.periphery(s, weighted=weighted), sorted(nx.periphery(g, weight=w)))
                self.assertEqual(alg.barycenter(s, weighted=weighted), sorted(nx.barycenter(g, weight=w)))
                self.assertAlmostEqual(
                    alg.average_shortest_path_length(s, weighted=weighted),
                    nx.average_shortest_path_length(g, weight=w),
                    places=12,
                )
                self.assertEqual(alg.wiener_index(s, weighted=weighted), nx.wiener_index(g, weight=w))

    def test_bounding_on_larger_sparse_graphs(self) -> None:
        for seed in range(4):
            s, g = connected_pair(100 + seed, 120, 30, directed=False)
            for weighted in (False, True):
                w = nx_weight(weighted)
                ecc = nx.eccentricity(g, weight=w)
                self.assertEqual(alg.eccentricity(s, weighted=weighted), ecc)
                self.assertEqual(alg.diameter(s, weighted=weighted), max(ecc.values()))
                self.assertEqual(alg.radius(s, weighted=weighted), min(ecc.values()))
                self.assertEqual(
                    alg.center(s, weighted=weighted), sorted(v for v, e in ecc.items() if e == min(ecc.values()))
                )
                self.assertEqual(
                    alg.periphery(s, weighted=weighted), sorted(v for v, e in ecc.items() if e == max(ecc.values()))
                )

    def test_disconnected_and_degenerate(self) -> None:
        s, _ = random_pair(2, 10, 5, directed=False)
        for f in (alg.eccentricity, alg.diameter, alg.radius, alg.center, alg.periphery, alg.barycenter):
            with self.assertRaises(cg.NotConnectedError):
                f(s)
        with self.assertRaises(cg.NotConnectedError):
            alg.average_shortest_path_length(s)
        self.assertIsNone(alg.wiener_index(s))
        d, _ = random_pair(2, 6, 7, directed=True)
        with self.assertRaises(cg.NotConnectedError):
            alg.diameter(d)
        one = cg.from_edges([], nodes=["a"], directed=False)
        self.assertEqual((alg.diameter(one), alg.radius(one), alg.center(one)), (0, 0, ["a"]))
        self.assertEqual(alg.average_shortest_path_length(one), 0.0)
        empty = cg.Graph(directed=False).commit()
        self.assertEqual(alg.eccentricity(empty), {})
        undefined: list[Callable[[cg.Snapshot], object]] = [
            alg.diameter,
            alg.radius,
            alg.center,
            alg.average_shortest_path_length,
            alg.wiener_index,
        ]
        for check in undefined:
            with self.assertRaises(cg.InvalidValueError):
                check(empty)
        self.assertNotIsInstance(cg.InvalidValueError("x"), cg.NotConnectedError)
        self.assertIsInstance(cg.NotConnectedError("x"), cg.InvalidValueError)

    def test_eccentricity_of_one_node_needs_only_its_own_reach(self) -> None:
        for weight in (1, 3):
            s = cg.from_edges([("a", "b", weight)])
            g = cg.to_networkx(s)
            for weighted in (False, True):
                want = nx.eccentricity(g, "a", weight="weight" if weighted else None)
                self.assertEqual(alg.eccentricity(s, "a", weighted=weighted), want)
                with self.assertRaises(cg.NotConnectedError):
                    alg.eccentricity(s, "b", weighted=weighted)
                with self.assertRaises(cg.NotConnectedError):
                    alg.eccentricity(s, weighted=weighted)
                with self.assertRaises(cg.NodeNotFoundError):
                    alg.eccentricity(s, "z", weighted=weighted)

    def test_efficiency(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 20, 35, directed=False, loops=True)
            self.assertAlmostEqual(alg.global_efficiency(s), nx.global_efficiency(g), places=12)
            self.assertAlmostEqual(alg.local_efficiency(s), nx.local_efficiency(g), places=12)
            for u, v in (("n00", "n01"), ("n02", "n17")):
                self.assertAlmostEqual(alg.efficiency(s, u, v), nx.efficiency(g, u, v), places=12)
        with self.assertRaises(cg.InvalidValueError):
            alg.efficiency(s, "n00", "n00")
        d, _ = random_pair(0, 5, 5, directed=True)
        with self.assertRaises(cg.GraphKindError):
            alg.global_efficiency(d)
        self.assertEqual(alg.global_efficiency(cg.Graph(directed=False).commit()), 0.0)


@needs_networkx
class Components(OracleCase):
    def test_undirected(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 30, 28, directed=False, loops=True)
            self.assertEqual(alg.connected_components(s), groups(nx.connected_components(g)))
            self.assertEqual(alg.number_connected_components(s), nx.number_connected_components(g))
            self.assertEqual(alg.is_connected(s), nx.is_connected(g))
            self.assertEqual(alg.isolates(s), sorted(nx.isolates(g)))
            self.assertEqual(alg.number_of_isolates(s), nx.number_of_isolates(g))
            self.assertEqual(alg.is_isolate(s, "n00"), nx.is_isolate(g, "n00"))
            simple = g.copy()
            simple.remove_edges_from(list(nx.selfloop_edges(simple)))
            self.assertEqual(alg.biconnected_components(s), groups(nx.biconnected_components(simple)))
            want_edges = sorted(sorted(tuple(sorted(e)) for e in c) for c in nx.biconnected_component_edges(simple))
            self.assertEqual(alg.biconnected_component_edges(s), [[tuple(e) for e in c] for c in want_edges])
            self.assertEqual(alg.is_biconnected(s), nx.is_biconnected(simple))
            self.assertEqual(alg.number_strongly_connected_components(s), nx.number_connected_components(g))
            self.assertEqual(alg.is_strongly_connected(s), nx.is_connected(g))
        for seed in range(4):
            s, g = connected_pair(seed, 12, 12, directed=False)
            self.assertEqual(alg.is_biconnected(s), nx.is_biconnected(g))
        two = cg.from_edges([("a", "b")], directed=False)
        self.assertTrue(alg.is_biconnected(two))
        self.assertFalse(alg.is_biconnected(cg.from_edges([], nodes=["a"], directed=False)))

    def test_directed(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 30, 45, directed=True, loops=True)
            self.assertEqual(alg.weakly_connected_components(s), groups(nx.weakly_connected_components(g)))
            self.assertEqual(alg.number_weakly_connected_components(s), nx.number_weakly_connected_components(g))
            self.assertEqual(alg.is_weakly_connected(s), nx.is_weakly_connected(g))
            self.assertEqual(alg.number_strongly_connected_components(s), nx.number_strongly_connected_components(g))
            self.assertEqual(alg.is_strongly_connected(s), nx.is_strongly_connected(g))
            self.assertEqual(alg.attracting_components(s), groups(nx.attracting_components(g)))
            self.assertEqual(alg.number_attracting_components(s), nx.number_attracting_components(g))
            self.assertEqual(alg.is_attracting_component(s), nx.is_attracting_component(g))
            self.assertEqual(alg.is_semiconnected(s), nx.is_semiconnected(g))
            members, edges = alg.condensation(s)
            self.assertEqual(members, groups(nx.strongly_connected_components(g)))
            self.assertEqual(members, sorted(members))
            c = nx.condensation(g)
            ours = {v: i for i, m in enumerate(members) for v in m}
            theirs = c.graph["mapping"]
            rep = {x: next(iter(c.nodes[x]["members"])) for x in c}
            want = sorted({(ours[rep[a]], ours[rep[b]]) for a, b in c.edges()})
            self.assertEqual(edges, want)
            self.assertEqual(len(set(theirs.values())), len(members))
        chain = cg.from_edges([("a", "b"), ("b", "c")])
        self.assertTrue(alg.is_semiconnected(chain))
        self.assertTrue(alg.is_strongly_connected(cg.from_edges([("a", "b"), ("b", "a")])))

    def test_kind_and_empty_errors(self) -> None:
        d = cg.from_edges([("a", "b")])
        u = cg.from_edges([("a", "b")], directed=False)
        for f in (
            alg.connected_components,
            alg.number_connected_components,
            alg.is_connected,
            alg.biconnected_components,
        ):
            with self.assertRaises(cg.GraphKindError):
                f(d)
        directed_only: list[Callable[[cg.Snapshot], object]] = [
            alg.weakly_connected_components,
            alg.condensation,
            alg.attracting_components,
            alg.is_semiconnected,
        ]
        for check in directed_only:
            with self.assertRaises(cg.GraphKindError):
                check(u)
        with self.assertRaises(cg.InvalidValueError):
            alg.is_connected(cg.Graph(directed=False).commit())
        with self.assertRaises(cg.InvalidValueError):
            alg.is_strongly_connected(cg.Graph().commit())
        self.assertEqual(alg.connected_components(cg.Graph(directed=False).commit()), [])


if __name__ == "__main__":
    unittest.main()
