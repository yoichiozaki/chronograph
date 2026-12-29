"""Black-box tests of index options (update policies, reverse direction, weak connectivity),
index exports, structural algorithms and lineage queries of the installed package.

A randomized differential test compares every index version against independent pure-Python
oracles (Dijkstra with a binary heap, union-find) along random version histories, and another one
the differences between indexes with those between NetworkX's answers for the two versions.
"""

from __future__ import annotations

import heapq
import itertools
import random
import unittest
from collections.abc import Callable
from pathlib import Path
from typing import Any, assert_type

import chronograph as cg
from _oracle import OracleCase, needs_networkx, nx
from chronograph import algorithms as alg
from chronograph import generators as gen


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


@needs_networkx
class Differences(OracleCase):
    """``diff`` of every index in random version trees: what NetworkX answers differently for the
    two versions, whatever their relation."""

    IDS = tuple(f"n{i:02}" for i in range(18))
    SOURCE, SINK = IDS[:2]

    def indexes(self, s: cg.Snapshot, policy: Any) -> dict[str, Any]:
        out: dict[str, Any] = {
            "paths": cg.sssp(s, self.SOURCE, policy=policy),
            "components": cg.connectivity(s, weak=True, policy=policy),
            "dominators": cg.dominators(s, self.SOURCE, policy=policy),
            "flow": cg.max_flow(s, self.SOURCE, self.SINK, policy=policy),
        }
        if s.directed:
            out["strong"] = cg.strong_components(s, policy=policy)
        else:
            out["forest"] = cg.spanning_forest(s, policy=policy)
            out["triangles"] = cg.triangles(s, policy=policy)
            out["cores"] = cg.core_numbers(s, policy=policy)
        return out

    def answers(self, s: cg.Snapshot) -> dict[str, dict[Any, Any]]:
        """What the indexes hold for every node (the forest: for its edges)."""
        h: Any = nx.DiGraph() if s.directed else nx.Graph()
        h.add_nodes_from(s.nodes())
        h.add_weighted_edges_from(s.edges())
        both = nx.DiGraph(h)  # an undirected edge as two arcs
        simple = h.copy()
        simple.remove_edges_from([(u, v) for u, v in h.edges if u == v])

        def names(groups: Any) -> dict[str, str]:
            return {n: min(group) for group in groups for n in group}

        idom = nx.immediate_dominators(both, self.SOURCE)
        idom.pop(self.SOURCE, None)
        # The nodes that still reach the sink of the reversed flow are the smallest source side.
        _, (_, side) = nx.minimum_cut(both.reverse(), self.SINK, self.SOURCE, capacity="weight")
        out: dict[str, dict[Any, Any]] = {
            "paths": dict.fromkeys(h) | nx.single_source_dijkstra_path_length(h, self.SOURCE),
            "components": names(nx.connected_components(both.to_undirected())),
            "dominators": dict.fromkeys(h) | idom,
            "flow": {n: n in side for n in h},
        }
        if s.directed:
            out["strong"] = names(nx.strongly_connected_components(h))
        else:
            forest = nx.minimum_spanning_tree(h).edges(data="weight")
            out["forest"] = {(min(u, v), max(u, v)): w for u, v, w in forest}
            out["triangles"] = nx.triangles(simple)
            out["cores"] = nx.core_number(simple)
        return out

    def expected(self, kind: str, old: dict[Any, Any], new: dict[Any, Any]) -> list[Any]:
        keys = old.keys() | new.keys() if kind == "forest" else old.keys() & new.keys()
        pairs = ((k, (old.get(k), new.get(k))) for k in sorted(keys))
        return [(k, (x, y)) for k, (x, y) in pairs if x != y]

    def edit(self, rng: random.Random, g: cg.Graph) -> None:
        u, v = rng.choice(self.IDS), rng.choice(self.IDS)
        # No two weights are equal, so there is one minimum spanning forest.
        self.weight += 1
        weight = rng.randrange(1, 40) * 10_000 + self.weight
        try:
            match rng.randrange(14):
                case 0:
                    g.add_node(u)
                case 1 if u not in (self.SOURCE, self.SINK):
                    g.remove_node(u)
                case 2 | 3 | 4 | 5 | 6 | 7:
                    g.add_edge(u, v, weight)
                case 8 | 9 | 10:
                    g.remove_edge(u, v)
                case _:
                    g.set_weight(u, v, weight)
        except (cg.NotFoundError, cg.InvalidValueError):
            pass

    def test_differences_match_networkx(self) -> None:
        self.weight = 0
        changes: dict[str, int] = {}
        for directed, policy in itertools.product((True, False), ("conservative", "dynamic")):
            rng = random.Random(f"{directed} {policy}")
            g = cg.Graph(directed=directed)
            g.add_nodes(self.IDS[:14])
            for _ in range(100):
                self.edit(rng, g)
            root = g.commit("root")
            versions = [(root, self.indexes(root, policy), self.answers(root))]
            for step in range(80):
                parent = rng.randrange(len(versions))
                w = versions[parent][0].branch()
                for _ in range(rng.randint(1, 4)):
                    self.edit(rng, w)
                s = w.commit(f"step {step}")
                versions.append((s, {k: i.at(s) for k, i in versions[parent][1].items()}, self.answers(s)))
                _, new, new_answers = versions[-1]
                # The parent, and any other version: an ancestor, a sibling, a cousin.
                for i in (parent, rng.randrange(len(versions))):
                    _, old, old_answers = versions[i]
                    for kind, index in new.items():
                        want = self.expected(kind, old_answers[kind], new_answers[kind])
                        with self.subTest(kind=kind, directed=directed, policy=policy, step=step, other=i):
                            self.assertEqual(list(old[kind].diff(index).items()), want)
                            back = self.expected(kind, new_answers[kind], old_answers[kind])
                            self.assertEqual(list(index.diff(old[kind]).items()), back)
                        changes[kind] = changes.get(kind, 0) + len(want)
        self.assertGreater(min(changes.values()), 100, changes)

    def test_differences_need_the_same_question_in_one_lineage(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 2), ("a", "c", 4)])
        s = g.commit("base")
        other = cg.from_edges(s.edges(), nodes=s.nodes(), directed=False)
        makers: list[Callable[[cg.Snapshot], Any]] = [
            lambda s: cg.connectivity(s),
            lambda s: cg.dominators(s, "a"),
            lambda s: cg.max_flow(s, "a", "c"),
            lambda s: cg.spanning_forest(s),
            lambda s: cg.triangles(s),
            lambda s: cg.core_numbers(s),
            lambda s: cg.strong_components(cg.from_edges(s.edges(), nodes=s.nodes())),
            lambda s: cg.local_index(s, lambda s, n: len(n)),
        ]
        for make in makers:
            index = make(s)
            self.assertEqual(index.diff(index), {})
            with self.assertRaises(cg.LineageError):
                index.diff(make(other))
        with self.assertRaisesRegex(cg.IndexMismatchError, "sources"):
            cg.dominators(s, "a").diff(cg.dominators(s, "b"))
        with self.assertRaisesRegex(cg.IndexMismatchError, "sinks"):
            cg.max_flow(s, "a", "b").diff(cg.max_flow(s, "a", "c"))
        with self.assertRaises(TypeError):
            cg.triangles(s).diff(cg.core_numbers(s))  # type: ignore[arg-type]
        # Edges are named in ID order, and an edge outside a forest has no weight in it.
        g.set_weight("c", "a", 1)
        forest = cg.spanning_forest(s)
        swap = forest.diff(forest.at(g.commit("cheaper")))
        assert_type(swap, dict[tuple[str, str], tuple[int | None, int | None]])
        self.assertEqual(swap, {("a", "c"): (None, 1), ("b", "c"): (2, None)})


class FunctionsAndIndexes(unittest.TestCase):
    """The table "Functions and indexes of the same measure" of ``docs/library.md``."""

    def test_the_table_lists_the_inputs_on_which_they_differ(self) -> None:
        nothing, no_arcs = cg.Graph(directed=False).commit(), cg.Graph(directed=True).commit()
        plain = cg.from_edges([("a", "b"), ("b", "c"), ("a", "c"), ("c", "d")], nodes="abcde", directed=False)
        looped = cg.from_edges([*plain.edges(), ("a", "a", 1), ("e", "e", 1)], directed=False)
        arcs = cg.from_edges([("a", "b"), ("b", "a"), ("b", "c"), ("c", "a"), ("c", "d")], nodes="abcde")
        both_ways = alg.to_undirected(arcs)

        def raises(error: type[Exception], *calls: Callable[[], object]) -> None:
            for call in calls:
                with self.assertRaises(error):
                    call()

        def core_loop() -> None:
            raises(cg.InvalidValueError, lambda: alg.core_number(looped), lambda: alg.k_core(looped, 1))
            self.assertEqual(cg.core_numbers(looped).core_numbers(), alg.core_number(plain))
            self.assertEqual(cg.core_numbers(looped).k_core(1), alg.k_core(plain, 1))

        def core_directed() -> None:
            # a and b are neighbors twice, once in each direction.
            self.assertEqual(alg.core_number(arcs), {"a": 2, "b": 2, "c": 2, "d": 1, "e": 0})
            pair = cg.from_edges([("a", "b"), ("b", "a")])
            self.assertEqual((alg.core_number(pair), alg.k_core(pair, 2)), ({"a": 2, "b": 2}, ["a", "b"]))
            raises(cg.GraphKindError, lambda: cg.core_numbers(arcs))

        def mean_of_nothing() -> None:
            raises(cg.InvalidValueError, lambda: alg.average_clustering(nothing))
            self.assertEqual(cg.triangles(nothing).average_clustering(), 0.0)

        def clustering_directed() -> None:
            # One of the 2 * (3 * 2 - 2 * 1) / 2 ways around c is closed for each arc between a and b.
            self.assertNotEqual(alg.clustering(arcs), alg.clustering(both_ways))
            self.assertNotEqual(alg.average_clustering(arcs), alg.average_clustering(both_ways))
            raises(cg.GraphKindError, lambda: cg.triangles(arcs))

        def connected_nothing() -> None:
            raises(cg.InvalidValueError, lambda: alg.is_connected(nothing))
            self.assertEqual(cg.connectivity(nothing).component_count, 0)

        def weak_undirected() -> None:
            raises(cg.GraphKindError, lambda: alg.weakly_connected_components(plain))
            self.assertEqual(cg.connectivity(plain, weak=True).components(), alg.connected_components(plain))

        def strong_undirected() -> None:
            self.assertEqual(alg.strongly_connected_components(plain), alg.connected_components(plain))
            raises(cg.GraphKindError, lambda: cg.strong_components(plain))

        def strong_nothing() -> None:
            raises(cg.InvalidValueError, lambda: alg.is_strongly_connected(no_arcs))
            self.assertEqual(cg.strong_components(no_arcs).component_count, 0)

        def acyclic_undirected() -> None:
            self.assertIs(alg.is_directed_acyclic_graph(gen.path_graph(3)), False)
            raises(cg.GraphKindError, lambda: cg.strong_components(gen.path_graph(3)))

        def pagerank_parameters() -> None:
            self.assertAlmostEqual(sum(cg.pagerank(arcs, damping=1).scores.values()), 1.0)
            self.assertAlmostEqual(sum(cg.pagerank(arcs, tolerance=0).scores.values()), 1.0)
            raises(
                cg.InvalidValueError,
                lambda: cg.pagerank_index(arcs, damping=1),
                lambda: cg.pagerank_index(arcs, tolerance=0),
            )

        def pagerank_iterations() -> None:
            short, exact = cg.pagerank(arcs, max_iterations=1), cg.pagerank(arcs, tolerance=1e-15).scores
            self.assertFalse(short.converged)
            index = cg.pagerank_index(arcs)
            self.assertLessEqual(sum(abs(x - exact[v]) for v, x in index.scores().items()), index.error_bound)
            self.assertGreater(sum(abs(x - exact[v]) for v, x in short.scores.items()), index.error_bound)

        checks = {
            ("`core_number`, `k_core`", "a graph with a self-loop"): core_loop,
            ("`core_number`, `k_core`", "a directed graph"): core_directed,
            ("`average_clustering`", "a graph without nodes"): mean_of_nothing,
            ("`clustering`, `average_clustering`", "a directed graph"): clustering_directed,
            ("`is_connected`", "a graph without nodes"): connected_nothing,
            ("`weakly_connected_components`", "an undirected graph"): weak_undirected,
            ("`strongly_connected_components`", "an undirected graph"): strong_undirected,
            ("`is_strongly_connected`", "a directed graph without nodes"): strong_nothing,
            ("`is_directed_acyclic_graph`", "an undirected graph"): acyclic_undirected,
            ("`pagerank`", "`damping=1` or `tolerance=0`"): pagerank_parameters,
            ("`pagerank`", "too few iterations for the tolerance"): pagerank_iterations,
        }
        page = (Path(__file__).resolve().parents[2] / "docs" / "library.md").read_text(encoding="utf-8")
        section = page.partition("## Functions and indexes of the same measure\n")[2].partition("\n## ")[0]
        rows = [
            [cell.strip() for cell in line.strip("|").split("|")] for line in section.splitlines() if line[:1] == "|"
        ]
        self.assertEqual({(row[0], row[2]) for row in rows[2:]}, set(checks))
        for row, check in checks.items():
            with self.subTest(row=row):
                check()

    def test_elsewhere_they_agree(self) -> None:
        for seed in range(12):
            rng = random.Random(seed)
            for directed, multigraph in itertools.product((False, True), repeat=2):
                g = cg.Graph(directed=directed, multigraph=multigraph)
                nodes = [str(i) for i in range(9)]
                g.add_nodes(nodes)
                add = g.add_parallel_edge if multigraph else g.add_edge
                for u, v in itertools.combinations_with_replacement(nodes, 2):
                    for _ in range(rng.choice([0, 0, 1, 1, 2]) if multigraph else rng.randint(0, 1)):
                        # Weights of 0 and loops too, but no loop where the cores are compared.
                        if u != v or seed % 2:
                            x, y = rng.sample([u, v], 2)
                            add(x, y, weight=rng.randint(0, 5))
                s = g.commit("random")
                with self.subTest(seed=seed, directed=directed, multigraph=multigraph):
                    near = cg.sssp(s, "0")
                    self.assertEqual(near.distances(), alg.single_source_dijkstra_path_length(s, "0"))
                    for v in nodes:
                        self.assertEqual(near.distance_to(v), alg.dijkstra_path_length(s, "0", v))
                    self.assertEqual(cg.dominators(s, "0").tree(), alg.dominator_tree(s, "0"))
                    flow, (value, (side, _)) = cg.max_flow(s, "0", "8"), alg.minimum_cut(s, "0", "8")
                    self.assertEqual((flow.value, flow.source_side()), (value, side))
                    if directed:
                        strong = cg.strong_components(s)
                        self.assertEqual(strong.components(), alg.strongly_connected_components(s))
                        self.assertEqual(strong.is_acyclic(), alg.is_directed_acyclic_graph(s))
                        weak = cg.connectivity(s, weak=True).components()
                        self.assertEqual(weak, alg.weakly_connected_components(s))
                        continue
                    self.assertEqual(cg.connectivity(s).components(), alg.connected_components(s))
                    self.assertEqual(cg.spanning_forest(s).edges(), alg.minimum_spanning_forest(s))
                    index = cg.triangles(s)
                    self.assertEqual(index.node_triangles(), alg.triangles(s))
                    self.assertEqual({v: index.clustering(v) for v in nodes}, alg.clustering(s))
                    self.assertAlmostEqual(index.average_clustering(), alg.average_clustering(s), places=12)
                    self.assertEqual(index.transitivity(), alg.transitivity(s))
                    if seed % 2 == 0:
                        cores = cg.core_numbers(s)
                        self.assertEqual(cores.core_numbers(), alg.core_number(s))
                        self.assertEqual(cores.k_core(cores.degeneracy), alg.k_core(s))


if __name__ == "__main__":
    unittest.main()
