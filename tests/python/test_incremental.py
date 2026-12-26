"""Black-box tests of the incremental PageRank and local-measure indexes in the installed package,
with NetworkX and recomputation as oracles."""

from __future__ import annotations

import gc
import os
import random
import unittest
import weakref
from collections.abc import Callable
from typing import Any

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - CI installs networkx
    nx = None

REQUIRE = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"
IDS = [f"n{i:02}" for i in range(14)]


def history(seed: int, directed: bool, versions: int = 30) -> list[cg.Snapshot]:
    """A random branching history of structural and attribute edits."""
    rng = random.Random(seed)
    g = cg.Graph(directed=directed)
    g.add_nodes(IDS[:7])
    out = [g.commit("root")]
    for i in range(versions):
        w = rng.choice(out).branch()
        for _ in range(rng.randrange(1, 5)):
            u, v = rng.choice(IDS), rng.choice(IDS)
            try:
                op = rng.randrange(6)
                if op == 0:
                    w.add_node(u)
                elif op == 1:
                    w.remove_node(u)
                elif op in (2, 3):
                    w.add_edge(u, v, rng.randrange(1, 4))
                elif op == 4:
                    w.remove_edge(u, v)
                else:
                    w.set_node_attr(u, "w", rng.randrange(5))
            except (KeyError, ValueError):
                pass
        out.append(w.commit(f"v{i}"))
    return out


@unittest.skipIf(nx is None and not REQUIRE, "networkx is not installed")
class PageRankAgainstNetworkX(unittest.TestCase):
    def test_scores_stay_within_tolerance(self) -> None:
        from networkx.algorithms.link_analysis.pagerank_alg import _pagerank_python

        tolerance = 1e-6
        for seed in range(8):
            for directed in (True, False):
                with self.subTest(seed=seed, directed=directed):
                    versions = history(seed, directed)
                    index = cg.pagerank_index(versions[0], tolerance=tolerance)
                    self.assertEqual(index.mode, "build")
                    rng = random.Random(seed)
                    for _ in range(25):
                        target = rng.choice(versions)
                        index = index.at(target)
                        self.assertLessEqual(index.error_bound, tolerance * 1.000001)
                        oracle = cg.to_networkx(target)
                        expected = _pagerank_python(oracle, alpha=0.85, weight=None, tol=1e-13, max_iter=10_000)
                        got = index.scores()
                        self.assertEqual(sorted(got), sorted(expected))
                        distance = sum(abs(got[k] - expected[k]) for k in got)
                        self.assertLessEqual(distance, tolerance + 1e-9)


class PageRankBasics(unittest.TestCase):
    def test_modes_stats_and_errors(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])
        v1 = g.commit("cycle")
        index = cg.pagerank_index(v1, damping=0.5, tolerance=1e-8)
        self.assertAlmostEqual(index.score("a"), 1 / 3, places=8)
        self.assertEqual((index.damping, index.tolerance), (0.5, 1e-8))
        g.add_node("d")
        g.add_edge("d", "a", 1)
        v2 = g.commit("d")
        moved = index.at(v2)
        self.assertEqual(moved.mode, "incremental")
        self.assertEqual(moved.version_id, v2.version_id)
        self.assertEqual(set(moved.stats), {"mode", "reason", "touched_nodes", "pushes", "cleanup"})
        self.assertIsNone(moved.stats["reason"])
        for node in ["a", "b", "c", "d"]:
            g.remove_node(node)
        emptied = moved.at(g.commit("empty"))
        self.assertEqual(emptied.mode, "rebuild")
        self.assertEqual(emptied.stats["reason"], "the target version has no nodes")
        self.assertAlmostEqual(sum(moved.scores().values()), 1.0, places=7)
        self.assertEqual(moved.at(v1).scores().keys(), index.scores().keys())
        self.assertIn("PageRankIndex(", repr(moved))
        with self.assertRaises(cg.NodeNotFoundError):
            moved.score("missing")
        with self.assertRaises(cg.LineageError):
            index.at(cg.Graph().commit())
        for bad in ({"damping": 1.0}, {"damping": -0.1}, {"tolerance": 0.0}):
            with self.subTest(bad=bad), self.assertRaises(cg.InvalidValueError):
                cg.pagerank_index(v1, **bad)


def neighborhood(s: cg.Snapshot, node: str) -> list[int]:
    """Number of neighbors (direction ignored) and the sum of their "w" attributes."""
    around = {n for n, _ in s.neighbors(node)} | {n for n, _ in s.predecessors(node)}
    total = 0
    for n in around:
        value = s.node_attr(n, "w", 0)
        assert isinstance(value, int)
        total += value
    return [len(around), total]


class LocalIndexes(unittest.TestCase):
    def test_values_match_recomputation(self) -> None:
        for seed in range(10):
            for directed in (True, False):
                with self.subTest(seed=seed, directed=directed):
                    versions = history(100 + seed, directed)
                    index = cg.local_index(versions[0], neighborhood)
                    rng = random.Random(seed)
                    for _ in range(20):
                        target = rng.choice(versions)
                        index = index.at(target)
                        expected = {n: neighborhood(target, n) for n in target.nodes()}
                        self.assertEqual(index.values(), expected)

    def test_differences_match_the_values(self) -> None:
        for directed in (False, True):
            versions = history(5, directed)
            index = cg.local_index(versions[0], neighborhood)
            indexes = {s: index.at(s) for s in versions}
            for a in versions:
                for b in versions[::3]:
                    old, new = indexes[a].values(), indexes[b].values()
                    want = {n: (old[n], new[n]) for n in a.nodes() if n in new and old[n] != new[n]}
                    self.assertEqual(list(indexes[a].diff(indexes[b]).items()), list(want.items()))

    def test_only_the_neighborhood_is_recomputed(self) -> None:
        g = cg.Graph(directed=False)
        ids = [f"v{i:03}" for i in range(200)]
        g.add_nodes(ids)
        g.add_edges([(ids[i], ids[i + 1], 1) for i in range(199)])
        base = g.commit("path")
        calls: list[str] = []

        def counted(s: cg.Snapshot, node: str) -> list[int]:
            calls.append(node)
            return neighborhood(s, node)

        index = cg.local_index(base, counted, radius=1)
        self.assertEqual((len(calls), index.mode, index.radius), (200, "build", 1))
        w = base.branch()
        w.set_node_attr("v100", "w", 7)
        calls.clear()
        moved = index.at(w.commit("attribute"))
        self.assertEqual(calls, ["v099", "v100", "v101"])
        self.assertEqual(moved.stats, {"mode": "incremental", "seeds": 1, "recomputed": 3, "removed": 0})
        self.assertEqual(moved.value("v099"), [2, 7])
        self.assertIs(moved.function, counted)
        with self.assertRaises(cg.NodeNotFoundError):
            moved.value("missing")

        class Stop(Exception):
            pass

        def failing(s: cg.Snapshot, node: str) -> int:
            raise Stop

        with self.assertRaises(Stop):
            cg.local_index(base, failing)
        with self.assertRaises(TypeError):
            cg.local_index(base, lambda s, n: object())  # type: ignore[arg-type, return-value]
        self.assertEqual(cg.local_index(base, lambda s, n: None).value("v000"), None)

    def test_results_nest_at_most_like_attribute_values(self) -> None:
        def nested(levels: int, leaf: Any) -> Any:
            for _ in range(levels):
                leaf = [leaf]
            return leaf

        def returning(value: Any, other: Any = None) -> Callable[[cg.Snapshot, str], Any]:
            return lambda s, node: value if node == "a" or other is None else other

        g = cg.Graph()
        empty = g.commit("empty")
        g.add_node("a")
        base = g.commit("a")
        g.add_node("b")
        grown = g.commit("a, b")
        # 32 levels, with a scalar or an empty container innermost (which counts as a level).
        for limit in (nested(32, 7), nested(31, []), nested(31, {})):
            with self.subTest(limit=str(limit)[30:]):
                too_deep = [limit]
                index = cg.local_index(base, returning(limit))
                self.assertEqual((index.value("a"), index.at(grown).value("b")), (limit, limit))
                self.assertEqual(cg.local_index(empty, returning(limit)).at(base).value("a"), limit)
                with self.assertRaises(cg.InvalidValueError):
                    cg.local_index(base, returning(too_deep))
                with self.assertRaises(cg.InvalidValueError):
                    cg.local_index(empty, returning(too_deep)).at(base)
                later = cg.local_index(base, returning(limit, too_deep))
                with self.assertRaises(cg.InvalidValueError):
                    later.at(grown)
                self.assertEqual((later.version_id, later.values()), (base.version_id, {"a": limit}))
        self.assertIsNone(cg.local_index(base, returning(None)).value("a"))

    def test_non_callables_are_rejected_up_front(self) -> None:
        empty = cg.Graph().commit()
        one = cg.from_edges([], nodes=["a"])
        bad: list[Any] = [None, 7, "len"]
        for snapshot in (empty, one):
            for function in bad:
                with self.subTest(nodes=snapshot.node_count, function=function), self.assertRaises(TypeError):
                    cg.local_index(snapshot, function)
        calls: list[str] = []

        def counted(s: cg.Snapshot, node: str) -> int:
            calls.append(node)
            return 1

        index = cg.local_index(empty, counted)
        self.assertEqual((calls, index.values()), ([], {}))
        w = empty.branch()
        w.add_node("a")
        self.assertEqual(index.at(w.commit()).values(), {"a": 1})
        self.assertEqual(calls, ["a"])

    def test_callback_cycles_are_collected(self) -> None:
        class Service:
            index: cg.LocalIndex | None = None

            def measure(self, s: cg.Snapshot, node: str) -> int:
                return len(s.neighbors(node))

        base = cg.from_edges([("x", "y")])
        w = base.branch()
        w.add_node("z")
        w.add_edge("y", "z")
        tip = w.commit("z")
        for moved in (False, True):
            with self.subTest(moved=moved):
                service = Service()
                service.index = cg.local_index(base, service.measure)
                if moved:
                    service.index = service.index.at(tip)
                self.assertTrue(any(r is service.index.function for r in gc.get_referents(service.index)))
                owner = weakref.ref(service)
                del service
                gc.collect()
                self.assertIsNone(owner())
        # A reachable index keeps its callback alive and calls it.
        index = cg.local_index(base, Service().measure)
        gc.collect()
        self.assertEqual(index.at(tip).values(), {"x": 1, "y": 1, "z": 0})


if __name__ == "__main__":
    unittest.main()
