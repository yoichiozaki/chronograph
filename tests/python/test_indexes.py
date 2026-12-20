"""Black-box tests of index options (update policies, reverse direction, weak connectivity),
index exports, structural algorithms and lineage queries of the installed package.

A randomized differential test compares every index version against independent pure-Python
oracles (Dijkstra with a binary heap, union-find) along random version histories.
"""

from __future__ import annotations

import heapq
import itertools
import random
import unittest

import chronograph as cg


def tokyo() -> cg.Snapshot:
    g = cg.Graph(directed=True)
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
    g.add_edges([("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9), ("Osaka", "Fukuoka", 4)])
    return g.commit("baseline")


def dijkstra(snapshot: cg.Snapshot, root: str, *, reverse: bool = False) -> dict[str, int]:
    """Oracle: exact distances from (or, reversed, to) ``root``."""
    adjacency: dict[str, list[tuple[str, int]]] = {n: [] for n in snapshot.nodes()}
    for u, v, w in snapshot.edges():
        if snapshot.directed:
            a, b = (v, u) if reverse else (u, v)
            adjacency[a].append((b, w))
        else:
            adjacency[u].append((v, w))
            adjacency[v].append((u, w))
    dist = {root: 0}
    heap = [(0, root)]
    while heap:
        d, u = heapq.heappop(heap)
        if d > dist[u]:
            continue
        for v, w in adjacency[u]:
            if v not in dist or d + w < dist[v]:
                dist[v] = d + w
                heapq.heappush(heap, (d + w, v))
    return dist


def weak_components(snapshot: cg.Snapshot) -> list[list[str]]:
    """Oracle: weakly connected components, each sorted, ordered by smallest ID."""
    parent = {n: n for n in snapshot.nodes()}

    def find(x: str) -> str:
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    for u, v, _ in snapshot.edges():
        parent[find(u)] = find(v)
    groups: dict[str, list[str]] = {}
    for n in snapshot.nodes():
        groups.setdefault(find(n), []).append(n)
    return sorted((sorted(g, key=lambda s: s.encode()) for g in groups.values()), key=lambda g: g[0].encode())


class Policies(unittest.TestCase):
    def test_dynamic_policy_repairs_a_closure_incrementally(self) -> None:
        base = tokyo()
        conservative = cg.sssp(base, "Tokyo")
        dynamic = cg.sssp(base, "Tokyo", policy="dynamic")
        self.assertEqual((conservative.policy, dynamic.policy), ("conservative", "dynamic"))
        g = base.branch()
        g.remove_edge("Nagoya", "Osaka")
        outage = g.commit("closure")
        slow = conservative.at(outage)
        fast = dynamic.at(outage)
        self.assertEqual(slow.mode, "rebuild")
        self.assertIn("removed", slow.stats["reason"] or "")
        self.assertEqual(fast.mode, "incremental")
        self.assertIsNone(fast.stats["reason"])
        self.assertEqual(fast.stats["invalidated_labels"], 2)
        self.assertFalse(fast.stats["densified"])
        self.assertEqual(fast.distances(), slow.distances())
        self.assertEqual(fast.distance_to("Fukuoka"), 13)
        self.assertEqual(fast.path_to("Fukuoka"), ["Tokyo", "Osaka", "Fukuoka"])
        self.assertEqual(fast.policy, "dynamic")
        self.assertEqual(dynamic.diff(fast), {"Osaka": (5, 9), "Fukuoka": (9, 13)})

    def test_with_policy_switches_future_updates_only(self) -> None:
        base = tokyo()
        paths = cg.sssp(base, "Tokyo")
        switched = paths.with_policy("dynamic")
        self.assertEqual((switched.mode, switched.version_id, switched.policy), ("build", base.version_id, "dynamic"))
        self.assertEqual(switched.distances(), paths.distances())
        g = base.branch()
        g.set_weight("Osaka", "Fukuoka", 10)
        moved = switched.at(g.commit())
        self.assertEqual((moved.mode, moved.distance_to("Fukuoka")), ("incremental", 15))
        self.assertEqual(paths.at(g.commit()).mode, "rebuild")
        # Raising an arc that more than half of the reachable labels depend on rebuilds.
        big = base.branch()
        big.set_weight("Tokyo", "Nagoya", 30)
        rebuilt = switched.at(big.commit())
        self.assertEqual(rebuilt.mode, "rebuild")
        self.assertIn("more than half", rebuilt.stats["reason"] or "")
        self.assertEqual(rebuilt.distance_to("Osaka"), 9)
        self.assertEqual(paths.policy, "conservative")

    def test_dynamic_connectivity_verifies_removals(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c", "d", "e"])
        g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("d", "e", 1)])
        base = g.commit()
        comps = cg.connectivity(base, policy="dynamic")
        self.assertEqual(comps.components(), [["a", "b", "c"], ["d", "e"]])
        cycle_cut = base.branch()
        cycle_cut.remove_edge("a", "b")
        kept = comps.at(cycle_cut.commit())
        self.assertEqual((kept.mode, kept.stats["verified_removals"]), ("incremental", 1))
        self.assertEqual(kept.component_count, 2)
        bridge_cut = base.branch()
        bridge_cut.remove_edge("d", "e")
        split = comps.at(bridge_cut.commit())
        self.assertEqual(split.mode, "rebuild")
        self.assertEqual(split.components(), [["a", "b", "c"], ["d"], ["e"]])
        self.assertEqual((split.component_size("a"), split.component_size("e")), (3, 1))
        self.assertEqual(cg.connectivity(base).at(cycle_cut.commit()).mode, "rebuild")


class Directions(unittest.TestCase):
    def test_reverse_index_measures_distances_to_the_root(self) -> None:
        base = tokyo()
        to_fukuoka = cg.sssp(base, "Fukuoka", direction="reverse")
        self.assertEqual(to_fukuoka.direction, "reverse")
        self.assertEqual(to_fukuoka.distances(), {"Fukuoka": 0, "Nagoya": 6, "Osaka": 4, "Tokyo": 9})
        self.assertEqual(to_fukuoka.path_to("Tokyo"), ["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
        self.assertEqual(to_fukuoka.tree(), {"Nagoya": "Osaka", "Osaka": "Fukuoka", "Tokyo": "Nagoya"})
        self.assertEqual(to_fukuoka.reachable_count, 4)
        forward = cg.sssp(base, "Fukuoka")
        self.assertEqual(forward.distances(), {"Fukuoka": 0})
        self.assertEqual(forward.reachable_count, 1)
        self.assertIsNone(forward.path_to("Tokyo"))
        self.assertEqual(cg.sssp(base, "Tokyo").tree(), {"Fukuoka": "Osaka", "Nagoya": "Tokyo", "Osaka": "Nagoya"})

    def test_weak_connectivity_of_directed_graphs(self) -> None:
        base = tokyo()
        with self.assertRaises(cg.GraphKindError):
            cg.connectivity(base)
        weak = cg.connectivity(base, weak=True)
        self.assertTrue(weak.weak)
        self.assertEqual(weak.component_count, 1)
        self.assertTrue(weak.connected("Fukuoka", "Tokyo"))
        self.assertIn("weak=True", repr(weak))


class Structure(unittest.TestCase):
    def test_strongly_connected_components_topological_sort_and_forest(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b", "c", "d"])
        g.add_edges([("a", "b", 1), ("b", "a", 1), ("b", "c", 1), ("d", "c", 1)])
        s = g.commit()
        self.assertEqual(cg.strongly_connected_components(s), [["a", "b"], ["c"], ["d"]])
        dag = cg.Graph()
        dag.add_nodes(["shirt", "tie", "jacket", "belt"])
        dag.add_edges([("shirt", "tie", 1), ("tie", "jacket", 1), ("belt", "jacket", 1)])
        self.assertEqual(cg.topological_sort(dag.commit()), ["belt", "shirt", "tie", "jacket"])
        u = cg.Graph(directed=False)
        u.add_nodes(["a", "b", "c", "d", "e"])
        u.add_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 7), ("d", "d", 0)])
        forest = cg.minimum_spanning_forest(u.commit())
        self.assertEqual(forest, [("a", "c", 2), ("b", "c", 1), ("c", "d", 7)])


class Lineage(unittest.TestCase):
    def test_history_ancestry_and_common_ancestor(self) -> None:
        g = cg.Graph()
        root = g.commit("root")
        g.add_node("a")
        mid = g.commit("mid")
        left = mid.branch()
        left.add_node("l")
        lsnap = left.commit("left")
        right = mid.branch()
        right.add_node("r")
        rsnap = right.commit("right")
        self.assertEqual(
            rsnap.history(), [(root.version_id, "root"), (mid.version_id, "mid"), (rsnap.version_id, "right")]
        )
        self.assertTrue(root.is_ancestor_of(lsnap))
        self.assertTrue(mid.is_ancestor_of(mid))
        self.assertFalse(lsnap.is_ancestor_of(rsnap))
        self.assertFalse(root.is_ancestor_of(tokyo()))
        self.assertEqual(cg.common_ancestor(lsnap, rsnap), mid.version_id)
        self.assertEqual(cg.common_ancestor(root, rsnap), root.version_id)


class Protocols(unittest.TestCase):
    def test_len_contains_and_iteration(self) -> None:
        g = cg.Graph()
        g.add_nodes(["b", "a"])
        self.assertEqual(len(g), 2)
        self.assertIn("a", g)
        self.assertNotIn("z", g)
        self.assertNotIn(1, g)
        s = g.commit()
        self.assertEqual((len(s), list(s), "b" in s, None in s), (2, ["a", "b"], True, False))
        self.assertEqual((s.out_degree("a"), s.in_degree("a")), (0, 0))
        self.assertFalse(cg.Graph().commit())


class BatchEdits(unittest.TestCase):
    def test_batch_removals_and_reweights_are_atomic(self) -> None:
        base = tokyo()
        g = base.branch()
        with self.assertRaises(cg.DuplicateNodeError):
            g.remove_nodes(["Osaka", "Osaka", "Kyoto"])
        with self.assertRaises(cg.NodeNotFoundError):
            g.remove_nodes(["Osaka", "Kyoto", "Osaka"])
        with self.assertRaises(cg.EdgeNotFoundError):
            g.remove_edges([("Tokyo", "Osaka"), ("Osaka", "Tokyo")])
        with self.assertRaises(cg.DuplicateEdgeError):
            g.set_weights([("Tokyo", "Osaka", 1), ("Tokyo", "Osaka", 2)])
        with self.assertRaises(TypeError):
            g.set_weights([("Tokyo", "Osaka", 1), ("Tokyo", "Nagoya", 1.5)])  # type: ignore[list-item]
        self.assertFalse(g.uncommitted)
        g.set_weights([("Tokyo", "Osaka", 1), ("Nagoya", "Osaka", 5)])
        g.remove_edges([("Tokyo", "Nagoya")])
        g.remove_nodes(["Fukuoka"])
        d = cg.diff(base, g.commit())
        self.assertEqual(d.removed_nodes, ["Fukuoka"])
        self.assertEqual(d.removed_edges, [("Osaka", "Fukuoka", 4), ("Tokyo", "Nagoya", 3)])
        self.assertEqual(d.weight_changes, [("Nagoya", "Osaka", 2, 5), ("Tokyo", "Osaka", 9, 1)])


class Differential(unittest.TestCase):
    """Random version histories: every index version equals an independent oracle."""

    def run_history(self, seed: int, directed: bool) -> None:
        rng = random.Random(seed)
        names = [f"n{i:02}" for i in range(24)]
        g = cg.Graph(directed=directed)
        g.add_nodes(names[:16])
        snap = g.commit("root")
        root = names[0]
        indexes = {
            (policy, direction): cg.sssp(snap, root, policy=policy, direction=direction)
            for policy in ("conservative", "dynamic")
            for direction in ("forward", "reverse")
        }
        components = {policy: cg.connectivity(snap, policy=policy, weak=True) for policy in ("conservative", "dynamic")}
        modes: set[str] = set()
        for step in range(60):
            work = snap.branch()
            for _ in range(rng.randint(1, 5)):
                present = [n for n in names if work.has_node(n)]
                u, v = rng.choice(present), rng.choice(present)
                action = rng.random()
                try:
                    if action < 0.45:
                        work.add_edge(u, v, rng.randint(0, 9))
                    elif action < 0.7:
                        work.remove_edge(u, v)
                    elif action < 0.9:
                        work.set_weight(u, v, rng.randint(0, 9))
                    elif action < 0.95:
                        work.add_node(rng.choice(names))
                    elif u != root:
                        work.remove_node(u)
                except (cg.NotFoundError, cg.InvalidValueError):
                    pass
            snap = work.commit(f"step {step}")
            for (policy, direction), index in list(indexes.items()):
                index = index.at(snap)
                indexes[(policy, direction)] = index
                modes.add(f"{policy}:{index.mode}")
                expected = dijkstra(snap, root, reverse=direction == "reverse")
                self.assertEqual(index.distances(), expected, (seed, step, policy, direction))
                self.assertEqual(index.reachable_count, len(expected))
                for node, pred in index.tree().items():
                    arc = (pred, node) if direction == "forward" else (node, pred)
                    self.assertEqual(expected[node], expected[pred] + snap.weight(*arc), (seed, step, node))
                for node in expected:
                    path = index.path_to(node)
                    assert path is not None
                    self.assertEqual(path[0] if direction == "forward" else path[-1], root)
                    cost = sum(snap.weight(a, b) for a, b in itertools.pairwise(path))
                    self.assertEqual(cost, expected[node], (seed, step, policy, direction, path))
            oracle = weak_components(snap)
            for policy, comps in list(components.items()):
                comps = comps.at(snap)
                components[policy] = comps
                self.assertEqual(comps.components(), oracle, (seed, step, policy))
                self.assertEqual(comps.component_count, len(oracle))
        self.assertIn("dynamic:incremental", modes)

    def test_directed_histories(self) -> None:
        for seed in range(4):
            with self.subTest(seed=seed):
                self.run_history(seed, directed=True)

    def test_undirected_histories(self) -> None:
        for seed in range(4):
            with self.subTest(seed=seed):
                self.run_history(100 + seed, directed=False)


if __name__ == "__main__":
    unittest.main()
