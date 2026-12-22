"""Black-box tests of the incremental minimum spanning forest (``spanning_forest``) of the
installed package.

Random branching version histories compare every index version (built, advanced with ``at``
under both policies, and advanced from an older version) with a pure-Python Kruskal that uses
the documented tie order, with ``minimum_spanning_forest`` and, when installed, with NetworkX:
its edges when all weights differ (the forest is then unique under any tie order) and its total
weight otherwise. ``CHRONOGRAPH_REQUIRE_NETWORKX=1`` (set by ``scripts/verify.py`` and CI) turns
the absence of NetworkX into a failure.
"""

from __future__ import annotations

import copy
import gc
import os
import random
import unittest
import weakref

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"

Edges = dict[tuple[str, str], int]
Forest = list[tuple[str, str, int]]


def kruskal(nodes: set[str], edges: Edges) -> Forest:
    """Kruskal with ties broken by (smaller ID, larger ID); IDs compare by UTF-8 bytes."""
    parent = {n: n for n in nodes}

    def find(x: str) -> str:
        while parent[x] != x:
            x = parent[x]
        return x

    out = []
    order = sorted(((w, u.encode(), v.encode(), u, v) for (u, v), w in edges.items() if u != v))
    for w, _, _, u, v in order:
        ru, rv = find(u), find(v)
        if ru != rv:
            parent[ru] = rv
            out.append((u, v, w))
    return sorted(out, key=lambda e: (e[0].encode(), e[1].encode()))


def key(u: str, v: str) -> tuple[str, str]:
    return (u, v) if u.encode() <= v.encode() else (v, u)


class Oracle(unittest.TestCase):
    def setUp(self) -> None:
        if nx is None and REQUIRE_NETWORKX:
            self.fail("networkx is required (CHRONOGRAPH_REQUIRE_NETWORKX=1)")

    def check(self, index: cg.SpanningForest, nodes: set[str], edges: Edges, distinct: bool, ctx: str) -> None:
        expected = kruskal(nodes, edges)
        got = index.edges()
        self.assertEqual(got, expected, ctx)
        self.assertEqual(got, cg.minimum_spanning_forest(index.snapshot), ctx)
        self.assertEqual(index.edge_count, len(expected), ctx)
        self.assertEqual(index.total_weight, sum(w for _, _, w in expected), ctx)
        members = {(u, v) for u, v, _ in expected}
        for u, v in edges:
            self.assertEqual(index.in_forest(u, v), (u, v) in members, ctx)
            self.assertEqual(index.in_forest(v, u), (u, v) in members, ctx)
        if nx is not None:
            g = nx.Graph()
            g.add_nodes_from(nodes)
            g.add_weighted_edges_from((u, v, w) for (u, v), w in edges.items())
            theirs = [(*key(u, v), d["weight"]) for u, v, d in nx.minimum_spanning_edges(g, data=True)]
            self.assertEqual(sum(w for _, _, w in theirs), index.total_weight, ctx)
            if distinct:
                self.assertEqual(sorted(theirs, key=lambda e: (e[0].encode(), e[1].encode())), got, ctx)

    def run_history(self, seed: int, distinct: bool) -> dict[str, int]:
        rng = random.Random(seed)
        fresh = iter(rng.sample(range(10**6), 10**4)) if distinct else None

        def weight() -> int:
            return next(fresh) if fresh is not None else rng.randrange(4)

        nodes = {f"v{i:02d}" for i in range(10)} | {"é", "Z"}
        edges: Edges = {}
        for _ in range(20):
            u, v = rng.choice(sorted(nodes)), rng.choice(sorted(nodes))
            edges.setdefault(key(u, v), weight())
        g = cg.Graph(directed=False)
        g.add_nodes(sorted(nodes))
        g.add_edges([(u, v, w) for (u, v), w in sorted(edges.items())])
        base = g.commit("base")
        versions = [
            (base, set(nodes), dict(edges), [cg.spanning_forest(base), cg.spanning_forest(base, policy="dynamic")])
        ]
        modes: dict[str, int] = {}
        counter = 0
        for step in range(18):
            snap0, nodes0, edges0, index0 = versions[-1 - rng.randrange(len(versions)) // 2]
            g = snap0.branch()
            nodes, edges = set(nodes0), dict(edges0)
            for _ in range(1 + rng.randrange(4)):
                roll = rng.randrange(10)
                names = sorted(nodes)
                if roll == 0:
                    counter += 1
                    name = f"n{counter:02d}"
                    g.add_node(name)
                    nodes.add(name)
                elif roll == 1 and len(names) > 3:
                    name = rng.choice(names)
                    g.remove_node(name)
                    nodes.discard(name)
                    edges = {k: w for k, w in edges.items() if name not in k}
                elif roll in (2, 3) and edges:
                    u, v = rng.choice(sorted(edges))
                    g.remove_edge(u, v)
                    del edges[(u, v)]
                elif roll in (4, 5) and edges:
                    u, v = rng.choice(sorted(edges))
                    w = weight()
                    g.set_weight(u, v, w)
                    edges[(u, v)] = w
                else:
                    u, v = rng.choice(names), rng.choice(names)
                    if key(u, v) not in edges:
                        w = weight()
                        g.add_edge(u, v, w)
                        edges[key(u, v)] = w
            snap = g.commit(f"step {step}")
            index = [x.at(snap) for x in index0]
            for x in index:
                self.check(x, nodes, edges, distinct, f"seed {seed} step {step} {x.policy}")
                modes[f"{x.policy}/{x.mode}"] = modes.get(f"{x.policy}/{x.mode}", 0) + 1
            old = versions[rng.randrange(len(versions))][0]
            if old.is_ancestor_of(snap):
                jump = cg.spanning_forest(old, policy="dynamic").at(snap)
                self.check(jump, nodes, edges, distinct, f"seed {seed} step {step} jump")
            versions.append((snap, nodes, edges, index))
        for snap, nodes, edges, index in versions:
            for x in index:
                self.check(x, nodes, edges, distinct, f"seed {seed} again {snap.version_id}")
        return modes

    def test_random_histories_with_ties(self) -> None:
        totals: dict[str, int] = {}
        for seed in range(25):
            for mode, n in self.run_history(seed, distinct=False).items():
                totals[mode] = totals.get(mode, 0) + n
        self.assertGreater(totals.get("dynamic/incremental", 0), 400, totals)
        self.assertGreater(totals.get("conservative/rebuild", 0), 100, totals)
        self.assertGreater(totals.get("conservative/incremental", 0), 50, totals)

    def test_random_histories_with_distinct_weights_match_networkx_edges(self) -> None:
        for seed in range(15):
            self.run_history(100 + seed, distinct=True)

    def test_multigraphs_use_the_cheapest_parallel_edge(self) -> None:
        rng = random.Random(9)
        names = [f"m{i}" for i in range(7)]
        g = cg.Graph(directed=False, multigraph=True)
        g.add_nodes(names)
        parallel: dict[tuple[str, str], dict[str, int]] = {}
        base = g.commit("base")
        index = [cg.spanning_forest(base), cg.spanning_forest(base, policy="dynamic")]
        for step in range(40):
            for _ in range(1 + rng.randrange(3)):
                pair = key(rng.choice(names), rng.choice(names))
                keys = parallel.setdefault(pair, {})
                w = rng.randrange(6)
                if keys and rng.randrange(3) == 0:
                    k = rng.choice(sorted(keys))
                    g.remove_parallel_edge(*pair, k)
                    del keys[k]
                elif keys and rng.randrange(2) == 0:
                    k = rng.choice(sorted(keys))
                    g.set_parallel_edge(*pair, k, weight=w)
                    keys[k] = w
                else:
                    keys[g.add_parallel_edge(*pair, w)] = w
            snap = g.commit(f"step {step}")
            edges = {pair: min(keys.values()) for pair, keys in parallel.items() if keys}
            index = [x.at(snap) for x in index]
            for x in index:
                self.check(x, set(names), edges, False, f"multigraph step {step} {x.policy}")
            if nx is not None:
                m = nx.MultiGraph()
                m.add_nodes_from(names)
                for pair, keys in parallel.items():
                    for k, w in keys.items():
                        m.add_edge(*pair, key=k, weight=w)
                total = sum(d["weight"] for _, _, _, d in nx.minimum_spanning_edges(m, data=True))
                self.assertEqual(index[1].total_weight, total)


class Behaviour(unittest.TestCase):
    def test_example_and_stats(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c", "d"])
        g.add_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 7)])
        base = g.commit("base")
        forest = cg.spanning_forest(base, policy="dynamic")
        self.assertEqual(forest.edges(), [("a", "c", 2), ("b", "c", 1), ("c", "d", 7)])
        self.assertEqual((forest.edge_count, forest.total_weight, forest.mode), (3, 10, "build"))
        self.assertEqual(forest.stats["scanned_edges"], 8)
        shortcut = base.branch()
        shortcut.add_edge("b", "d", 3)
        v2 = forest.at(shortcut.commit("shortcut"))
        s = v2.stats
        self.assertEqual((v2.mode, v2.total_weight), ("incremental", 6))
        self.assertEqual((s["inserted_edges"], s["swapped_edges"], s["removed_edges"]), (1, 1, 0))
        self.assertTrue(v2.in_forest("d", "b") and not v2.in_forest("c", "d"))
        self.assertEqual(
            sorted(s),
            sorted(
                [
                    "mode",
                    "reason",
                    "version_steps",
                    "changed_edges",
                    "scanned_edges",
                    "tree_steps",
                    "inserted_edges",
                    "removed_edges",
                    "swapped_edges",
                    "reconnected_edges",
                    "copied_blocks",
                ]
            ),
        )
        s["reason"] = "changed"
        self.assertIsNone(v2.stats["reason"])
        closure = base.branch()
        closure.remove_edge("b", "c")
        target = closure.commit("closure")
        repaired = forest.at(target)
        self.assertEqual((repaired.mode, repaired.stats["reconnected_edges"]), ("incremental", 1))
        self.assertEqual(repaired.edges(), cg.minimum_spanning_forest(target))
        rebuilt = forest.with_policy("conservative").at(target)
        self.assertEqual(rebuilt.mode, "rebuild")
        self.assertIn("removed", rebuilt.stats["reason"] or "")
        self.assertEqual(rebuilt.edges(), repaired.edges())
        same = forest.at(base)
        self.assertEqual((same.version_id, same.mode, same.edges()), (forest.version_id, "build", forest.edges()))
        self.assertTrue(repr(v2).startswith("SpanningForest(version_id='"))
        self.assertIn("total_weight=6", repr(v2))
        self.assertIs(copy.copy(v2), v2)
        self.assertIs(copy.deepcopy(v2), v2)

    def test_errors(self) -> None:
        d = cg.from_edges([("a", "b", 1)])
        with self.assertRaises(cg.GraphKindError):
            cg.spanning_forest(d)
        u = cg.from_edges([("a", "b", 1)], directed=False)
        with self.assertRaises(cg.InvalidValueError):
            cg.spanning_forest(u, policy="eager")  # type: ignore[arg-type]
        forest = cg.spanning_forest(u)
        with self.assertRaises(cg.NodeNotFoundError):
            forest.in_forest("a", "zz")
        with self.assertRaises(TypeError):
            forest.in_forest("a", 3)  # type: ignore[arg-type]
        self.assertFalse(forest.in_forest("a", "a"))
        left, right = u.branch(), u.branch()
        left.add_node("l")
        right.add_node("r")
        moved = forest.at(left.commit("left"))
        with self.assertRaises(cg.LineageError):
            moved.at(right.commit("right"))
        with self.assertRaises(cg.LineageError):
            forest.at(cg.from_edges([("a", "b", 1)], directed=False))
        with self.assertRaises(TypeError):
            cg.SpanningForest()  # type: ignore[call-arg]

    def test_large_weights_are_exact(self) -> None:
        top = 2**64 - 1
        u = cg.from_edges([("a", "b", top), ("b", "c", top), ("a", "c", top)], directed=False)
        forest = cg.spanning_forest(u, policy="dynamic")
        self.assertEqual(forest.total_weight, 2 * top)
        self.assertEqual(forest.edges(), [("a", "b", top), ("a", "c", top)])

    def test_indexes_survive_their_graphs(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 3)
        forest = cg.spanning_forest(g.commit(""))
        probe = weakref.ref(forest)
        del g
        gc.collect()
        self.assertEqual(forest.edges(), [("a", "b", 3)])
        self.assertEqual(forest.snapshot.edge_count, 1)
        del forest
        gc.collect()
        self.assertIsNone(probe())


if __name__ == "__main__":
    unittest.main()
