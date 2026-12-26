"""Black-box tests of multigraphs (keyed parallel edges) in the installed package, with NetworkX's
MultiGraph and MultiDiGraph as the oracle."""

from __future__ import annotations

import os
import pickle
import random
import unittest
from collections.abc import Callable
from typing import Any, assert_type

import chronograph as cg
from chronograph import algorithms as alg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - CI installs networkx
    nx = None

REQUIRE = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"
IDS = ["a", "b", "c", "d", "e"]


def random_multigraph(seed: int) -> tuple[cg.Snapshot, Any]:
    """The same random multigraph in chronograph and NetworkX."""
    rng = random.Random(seed)
    directed = seed % 2 == 0
    g = cg.Graph(directed=directed, multigraph=True)
    g.add_nodes(IDS)
    oracle = nx.MultiDiGraph() if directed else nx.MultiGraph()
    oracle.add_nodes_from(IDS)
    for _ in range(rng.randrange(4, 16)):
        u, v = rng.choice(IDS), rng.choice(IDS)
        w = rng.randrange(1, 9)
        tag = rng.choice(["rail", "road"])
        key = g.add_parallel_edge(u, v, w, {"tag": tag})
        oracle.add_edge(u, v, key=key, weight=w, tag=tag)
    for _ in range(rng.randrange(3)):
        edges = g.commit().parallel_edges()
        if edges:
            u, v, key, _ = rng.choice(edges)
            g.remove_parallel_edge(u, v, key)
            oracle.remove_edge(u, v, key=key)
    return g.commit("random"), oracle


@unittest.skipIf(nx is None and not REQUIRE, "networkx is not installed")
class AgainstNetworkX(unittest.TestCase):
    def test_parallel_edges_projection_and_round_trip(self) -> None:
        for seed in range(20):
            with self.subTest(seed=seed):
                s, oracle = random_multigraph(seed)
                self.assertTrue(s.multigraph)
                expected = sorted(
                    (min(u, v) if not s.directed else u, max(u, v) if not s.directed else v, k, d["weight"])
                    for u, v, k, d in oracle.edges(keys=True, data=True)
                )
                self.assertEqual(s.parallel_edges(), expected)
                self.assertEqual(s.parallel_edge_count, oracle.number_of_edges())
                # The projection: one edge per connected pair with the smallest weight.
                for u, v, w in s.edges():
                    self.assertEqual(w, min(d["weight"] for d in oracle.get_edge_data(u, v).values()))
                self.assertEqual(
                    s.edge_count, len({(u, v) if s.directed else frozenset((u, v)) for u, v in oracle.edges()})
                )
                back = cg.to_networkx(s)
                self.assertTrue(back.is_multigraph())
                self.assertEqual(sorted(back.edges(keys=True, data=True)), sorted(oracle.edges(keys=True, data=True)))
                again = cg.from_networkx(oracle, attributes=True)
                self.assertEqual(again.parallel_edges(data=True), s.parallel_edges(data=True))
                self.assertEqual(again.content_digest(), s.content_digest())
                restored = pickle.loads(pickle.dumps(s))
                self.assertEqual(restored.parallel_edges(data=True), s.parallel_edges(data=True))

    def test_shortest_paths_take_the_cheapest_parallel_edge(self) -> None:
        for seed in range(20):
            with self.subTest(seed=seed):
                s, oracle = random_multigraph(seed)
                expected = nx.single_source_dijkstra_path_length(oracle, "a")
                paths = cg.sssp(s, "a")
                self.assertEqual(paths.distances(), expected)
                self.assertEqual(alg.single_source_dijkstra_path_length(s, "a"), expected)

    def test_attributes_named_like_add_edge_parameters_round_trip(self) -> None:
        for directed in (True, False):
            for name in ("key", "self", "u_for_edge", "v_for_edge", "attr"):
                with self.subTest(directed=directed, name=name):
                    edges = [("x", "y", 2, {name: 3}), ("y", "x", 4, {name: 5})]
                    s = cg.from_edges(edges, directed=directed, multigraph=True)
                    back = cg.to_networkx(s)
                    self.assertEqual(
                        sorted((d[name], d["weight"]) for _, _, d in back.edges(data=True)), [(3, 2), (5, 4)]
                    )
                    again = cg.from_networkx(back, attributes=True)
                    self.assertEqual(again.parallel_edges(data=True), s.parallel_edges(data=True))
        # A weight attribute named "key" is independent of the edge keys too.
        s = cg.from_edges([("x", "y", 2, {"a": 1})], multigraph=True)
        back = cg.to_networkx(s, weight="key")
        self.assertEqual(list(back.edges(keys=True, data=True)), [("x", "y", "0", {"a": 1, "key": 2})])
        again = cg.from_networkx(back, weight="key", attributes=True)
        self.assertEqual(again.parallel_edges(data=True), s.parallel_edges(data=True))
        with self.assertRaises(cg.InvalidValueError):
            cg.to_networkx(cg.from_edges([("x", "y", 2, {"key": 1})], multigraph=True), weight="key")


class Basics(unittest.TestCase):
    def test_editing_and_errors(self) -> None:
        g = cg.Graph(directed=False, multigraph=True)
        self.assertTrue(g.multigraph)
        self.assertIn("multigraph=True", repr(g))
        g.add_nodes(["Tokyo", "Osaka"])
        self.assertEqual(g.add_parallel_edge("Tokyo", "Osaka", 150, {"line": "Nozomi"}), "0")
        self.assertEqual(g.add_parallel_edge("Osaka", "Tokyo", 480, key="night bus"), "night bus")
        self.assertEqual(g.add_parallel_edge("Tokyo", "Osaka", 200), "2")
        self.assertEqual(g.weight("Tokyo", "Osaka"), 150)
        self.assertEqual(
            g.parallel_edges("Osaka", "Tokyo"),
            [("Osaka", "Tokyo", "0", 150), ("Osaka", "Tokyo", "2", 200), ("Osaka", "Tokyo", "night bus", 480)],
        )
        with self.assertRaises(cg.ParallelEdgeExistsError) as exists:
            g.add_parallel_edge("Tokyo", "Osaka", 1, key="0")
        self.assertEqual((exists.exception.edge, exists.exception.key), (("Tokyo", "Osaka"), "0"))
        self.assertIsInstance(exists.exception, cg.EdgeExistsError)
        with self.assertRaises(cg.ParallelEdgeNotFoundError) as missing:
            g.remove_parallel_edge("Tokyo", "Osaka", "9")
        self.assertEqual(missing.exception.key, "9")
        self.assertIn("'9'", str(missing.exception))
        self.assertIsInstance(missing.exception, KeyError)
        refused: list[Callable[[], object]] = [
            lambda: g.add_edge("Tokyo", "Tokyo"),
            lambda: g.set_weight("Tokyo", "Osaka", 1),
            lambda: g.remove_edge("Tokyo", "Osaka"),
            lambda: g.set_edge_attr("Tokyo", "Osaka", "k", 1),
        ]
        for call in refused:
            with self.assertRaises(cg.GraphKindError):
                call()
        with self.assertRaises(TypeError):
            g.add_parallel_edge("Tokyo", "Osaka", 1, key=7)  # type: ignore[arg-type]
        g.set_parallel_edge("Tokyo", "Osaka", "0", weight=90)
        g.set_parallel_edge("Tokyo", "Osaka", "2", attrs={"line": "Hikari"})
        v1 = g.commit("routes")
        self.assertEqual(v1.weight("Osaka", "Tokyo"), 90)
        self.assertEqual(v1.parallel_edge("Tokyo", "Osaka", "0"), (90, {"line": "Nozomi"}))
        self.assertEqual(v1.parallel_edge("Tokyo", "Osaka", "2"), (200, {"line": "Hikari"}))
        self.assertEqual(v1.parallel_edge_count, 3)
        g.remove_parallel_edge("Tokyo", "Osaka", "0")
        v2 = g.commit("no Nozomi")
        self.assertEqual(v2.weight("Tokyo", "Osaka"), 200)
        history = v2.parallel_edge_history("Tokyo", "Osaka", "0")
        self.assertEqual([(old, new) for _, old, new in history][-1], ((90, {"line": "Nozomi"}), None))
        simple = cg.Graph()
        simple.add_nodes(["a", "b"])
        with self.assertRaises(cg.GraphKindError):
            simple.add_parallel_edge("a", "b")
        with self.assertRaises(cg.GraphKindError):
            _ = simple.commit().parallel_edge_count
        # Both endpoints or neither: the stubs reject one alone too.
        with self.assertRaises(TypeError):
            v2.parallel_edges("Tokyo")  # type: ignore[call-overload]
        with self.assertRaises(TypeError):
            v2.parallel_edges(v="Tokyo", data=True)  # type: ignore[call-overload]
        flag = bool(len(v2))
        assert_type(v2.parallel_edges(), list[tuple[str, str, str, int]])
        assert_type(v2.parallel_edges("Tokyo", "Osaka"), list[tuple[str, str, str, int]])
        assert_type(v2.parallel_edges(data=True), list[tuple[str, str, str, int, dict[str, cg.AttrValue]]])
        assert_type(
            v2.parallel_edges("Tokyo", "Osaka", data=True), list[tuple[str, str, str, int, dict[str, cg.AttrValue]]]
        )
        assert_type(
            v2.parallel_edges(data=flag),
            list[tuple[str, str, str, int]] | list[tuple[str, str, str, int, dict[str, cg.AttrValue]]],
        )
        assert_type(
            v2.parallel_edges("Tokyo", "Osaka", data=flag),
            list[tuple[str, str, str, int]] | list[tuple[str, str, str, int, dict[str, cg.AttrValue]]],
        )

    def test_batches_equal_one_call_per_edge(self) -> None:
        for seed in range(30):
            rng = random.Random(seed)
            g = cg.Graph(directed=seed % 2 == 0, multigraph=True)
            g.add_nodes(IDS)
            g.add_parallel_edges([("a", "b", "3", 4), ("b", "a", None, 2, {"tag": "x"})])
            base = g.commit()
            edges: list[Any] = []
            for _ in range(rng.randrange(1, 25)):
                key = rng.choice([None, None, None, "3", f"k{rng.randrange(40)}"])
                edge = (rng.choice("abc"), rng.choice("abc"), key, rng.choice([0, 1, 7, 2**64 - 1]))
                edges.append(rng.choice([edge, list(edge), (*edge, None), (*edge, {"tag": [rng.random()]})]))
            single, batch = base.branch(), base.branch()
            with self.subTest(seed=seed):
                try:
                    keys = [single.add_parallel_edge(e[0], e[1], e[3], *e[4:], key=e[2]) for e in edges]
                except cg.ParallelEdgeExistsError as exc:
                    with self.assertRaises(cg.ParallelEdgeExistsError) as caught:
                        batch.add_parallel_edges(iter(edges))
                    self.assertEqual((caught.exception.edge, caught.exception.key), (exc.edge, exc.key))
                    self.assertFalse(batch.uncommitted)
                else:
                    self.assertEqual(batch.add_parallel_edges(iter(edges)), keys)
                    self.assertEqual(batch.commit().to_bytes(), single.commit().to_bytes())

    def test_a_rejected_batch_reports_its_first_problem_and_changes_nothing(self) -> None:
        g = cg.Graph(multigraph=True)
        g.add_nodes(["a", "b"])
        g.add_parallel_edge("a", "b", 1, key="k")
        base = g.commit()

        def failing() -> Any:
            yield ("a", "b", None, 5)
            raise RuntimeError("the source failed")

        good = ("a", "b", "new", 5, {"x": 1})
        cases: list[tuple[Any, type[Exception]]] = [
            ([good, good], cg.ParallelEdgeExistsError),
            ([good, ("a", "b", "k", 5), ("a", "gone", None, 5)], cg.ParallelEdgeExistsError),
            ([good, ("a", "gone", None, 5), ("a", "b", "k", 5)], cg.NodeNotFoundError),
            ([good, ("a", "gone", None, 5), ("a", "b", None, -1)], cg.NodeNotFoundError),
            ([good, ("", "b", None, 5), ("a", "b", None, -1)], cg.NodeNotFoundError),
            ([good, ("a", "b", None, -1), ("a", "gone", None, 5)], cg.InvalidWeightError),
            ([good, ("a", "b", None, 2**64)], cg.LimitExceededError),
            ([good, ("a", "b", 7, 5)], TypeError),
            ([good, ("a", "b", None, True)], TypeError),
            ([good, ("a", "b", None, 5, {"x": None})], cg.InvalidValueError),
            ([good, ("a", "b", None, 5, [1])], TypeError),
            ([good, ("a", "b", 5)], TypeError),
            ([good, "abcd"], TypeError),
            (failing(), RuntimeError),
            (7, TypeError),
        ]
        for edges, error in cases:
            with self.subTest(edges=edges):
                w = base.branch()
                w.add_node("c")
                w.add_parallel_edge("b", "c", 3)
                with self.assertRaises(error):
                    w.add_parallel_edges(edges)
                expected = base.branch()
                expected.add_node("c")
                expected.add_parallel_edge("b", "c", 3)
                self.assertEqual(w.commit().to_bytes(), expected.commit().to_bytes())
        with self.assertRaises(cg.GraphKindError):
            cg.Graph().add_parallel_edges([])
        assert_type(base.branch().add_parallel_edges([]), list[str])

    def test_merges_combine_parallel_edges(self) -> None:
        g = cg.Graph(multigraph=True)
        g.add_nodes(["a", "b"])
        g.add_parallel_edge("a", "b", 5, key="k")
        base = g.commit("base")
        ours = base.branch()
        ours.add_parallel_edge("a", "b", 3, key="ours")
        theirs = base.branch()
        theirs.add_parallel_edge("a", "b", 1, key="theirs")
        theirs.remove_parallel_edge("a", "b", "k")
        merged = cg.merge(ours.commit("ours"), theirs.commit("theirs"), "merge")
        self.assertEqual([k for _, _, k, _ in merged.parallel_edges()], ["ours", "theirs"])
        self.assertEqual(merged.weight("a", "b"), 1)
        x = base.branch()
        x.set_parallel_edge("a", "b", "k", weight=7)
        y = base.branch()
        y.set_parallel_edge("a", "b", "k", weight=8)
        with self.assertRaises(cg.MergeConflictError):
            cg.merge(x.commit("x"), y.commit("y"))
        d = cg.diff(base, merged)
        self.assertEqual(d.weight_changes, [("a", "b", 5, 1)])
        self.assertEqual(len(d.edge_attr_changes), 3)

    def test_from_edges_and_algorithms(self) -> None:
        s = cg.from_edges(
            [("s", "m", 5, {"cost": 0.5, "time": [1]}), ("s", "m", 2, {"cost": 9.0, "time": 7}), ("m", "t", 4)],
            multigraph=True,
        )
        self.assertEqual([k for _, _, k, _ in s.parallel_edges("s", "m")], ["0", "1"])
        self.assertEqual(cg.sssp(s, "s").distance_to("t"), 6)
        self.assertEqual(alg.dijkstra_path_length(s, "s", "t", weight="cost"), 4.5)
        self.assertEqual(alg.earliest_arrival_times(s, "s", 0)["m"], 1)
        window = alg.time_window(s, 5, 10)
        self.assertTrue(window.multigraph)
        self.assertEqual(window.parallel_edges(), [("s", "m", "1", 2)])
        self.assertEqual(cg.Snapshot.from_bytes(s.to_bytes()).parallel_edges(data=True), s.parallel_edges(data=True))


if __name__ == "__main__":
    unittest.main()
