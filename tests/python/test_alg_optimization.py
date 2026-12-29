"""Algorithm library: matchings, bipartite graphs, cliques, coloring, covers, cohesive
subgraphs, flows and cuts, checked against NetworkX (pure-Python code paths) and brute force."""

from __future__ import annotations

import itertools
import random
import time
import unittest
from typing import Any

import chronograph as cg
from _oracle import OracleCase, build, connected_pair, groups, names, needs_networkx, nx, random_pair
from chronograph import algorithms as alg
from chronograph import generators as gen

SEEDS = range(6)


def weight_of(g: Any, edges: list[tuple[str, str]]) -> int:
    return sum(g[u][v]["weight"] for u, v in edges)


def random_bipartite(seed: int, a: int, b: int, m: int) -> tuple[cg.Snapshot, Any, list[str]]:
    rng = random.Random(seed)
    top = [f"a{i:02}" for i in range(a)]
    bottom = [f"b{i:02}" for i in range(b)]
    edges: set[tuple[str, str]] = set()
    while len(edges) < m:
        edges.add((rng.choice(top), rng.choice(bottom)))
    # Sorted, so that weights do not depend on the per-process string hash order.
    s, g = build(False, top + bottom, [(u, v, rng.randint(1, 20)) for u, v in sorted(edges)])
    return s, g, top


@needs_networkx
class Matching(OracleCase):
    def test_max_weight_matching(self) -> None:
        for seed, maxcard in itertools.product(range(25), (False, True)):
            s, g = random_pair(seed, 16 + seed % 7, 30 + seed, directed=False, wmax=30, loops=True)
            got = alg.max_weight_matching(s, maxcardinality=maxcard)
            want = nx.max_weight_matching(g, maxcardinality=maxcard)
            self.assertTrue(nx.is_matching(g, set(got)))
            self.assertEqual(weight_of(g, got), weight_of(g, list(want)), seed)
            if maxcard:
                self.assertEqual(len(got), len(want))
            unit = alg.max_weight_matching(s, maxcardinality=True, weighted=False)
            self.assertEqual(len(unit), len(nx.max_weight_matching(g, maxcardinality=True, weight=None)))
            mn = alg.min_weight_matching(s)
            want_min = nx.min_weight_matching(g)
            self.assertEqual((len(mn), weight_of(g, mn)), (len(want_min), weight_of(g, list(want_min))))

    def test_dense_and_structured_graphs(self) -> None:
        for graph in (nx.petersen_graph(), nx.complete_graph(9), nx.cycle_graph(11), nx.grid_2d_graph(4, 5)):
            g = nx.relabel_nodes(graph, lambda v: f"x{v}" if not isinstance(v, tuple) else f"x{v[0]}{v[1]}")
            rng = random.Random(1)
            for u, v in g.edges():
                g[u][v]["weight"] = rng.randint(1, 50)
            s = cg.from_networkx(g)
            self.assertEqual(weight_of(g, alg.max_weight_matching(s)), weight_of(g, list(nx.max_weight_matching(g))))

    def test_maximal_and_checks(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 15, 25, directed=False, loops=True)
            m = alg.maximal_matching(s)
            self.assertEqual(sorted(m), sorted(tuple(sorted(e)) for e in nx.maximal_matching(g)))
            self.assertTrue(alg.is_maximal_matching(s, m))
            self.assertTrue(alg.is_matching(s, m))
            self.assertEqual(alg.is_perfect_matching(s, m), nx.is_perfect_matching(g, set(m)))
            self.assertEqual(alg.is_matching(s, dict(m)), True)
            if m:
                self.assertFalse(
                    alg.is_maximal_matching(s, m[1:]) and len(m) > 1 and not nx.is_maximal_matching(g, set(m[1:]))
                )
            iso = [v for v in g if g.degree(v) == 0]
            if iso:
                with self.assertRaises(cg.InvalidValueError):
                    alg.min_edge_cover(s)
            else:
                cover = alg.min_edge_cover(s)
                self.assertEqual(len(cover), len(nx.min_edge_cover(g)))
                self.assertEqual({v for e in cover for v in e}, set(g))


@needs_networkx
class Bipartite(OracleCase):
    def test_automatic_top_contains_the_smallest_node(self) -> None:
        for s, bottom in [(gen.path_graph(1), []), (cg.from_edges([("1", "0")], directed=True), ["1"])]:
            with self.subTest(bottom=bottom):
                self.assertEqual(alg.bipartite_sets(s), (["0"], bottom))
                self.assertEqual(alg.bipartite_sets(s, bottom), (bottom, ["0"]))

    def test_shortest_matching_phases(self) -> None:
        edges = [(u, v) for u, v in ("ax", "ay", "az", "by", "bz", "cx")]
        s = cg.from_edges(edges, directed=False)
        first = alg.hopcroft_karp_matching(cg.from_edges(edges[:-1], directed=False), ["a", "b"])
        self.assertEqual(first, [("a", "x"), ("b", "y")])
        final = alg.hopcroft_karp_matching(s, ["a", "b", "c"])
        # c has only x, already taken in phase one. The second phase flips c-x-a-z.
        self.assertEqual(len(set(first) ^ set(final)), 3)
        self.assertEqual(final, [("a", "z"), ("b", "y"), ("c", "x")])

    def test_recognition_and_matching(self) -> None:
        for seed in SEEDS:
            s, g, top = random_bipartite(seed, 8, 10, 25)
            self.assertTrue(alg.is_bipartite(s))
            self.assertEqual(alg.bipartite_color(s), nx.bipartite.color(g))
            self.assertTrue(alg.is_bipartite_node_set(s, top))
            m = alg.hopcroft_karp_matching(s, top)
            want = nx.bipartite.hopcroft_karp_matching(g, top)
            self.assertEqual(len(m), len(want) // 2)
            self.assertTrue(nx.is_matching(g, set(m)))
            self.assertEqual(len(alg.hopcroft_karp_matching(s)), len(m))
            cover = alg.bipartite_vertex_cover(s, m, top)
            self.assertEqual(len(cover), len(m))
            self.assertTrue(alg.is_vertex_cover(s, cover))
            self.assertAlmostEqual(alg.bipartite_density(s, top), nx.bipartite.density(g, top), places=12)
            proj = alg.bipartite_projected_graph(s, top)
            self.assertEqual(
                sorted((u, v) for u, v, _ in proj.edges()),
                sorted(tuple(sorted(e)) for e in nx.bipartite.projected_graph(g, top).edges()),
            )
            wproj = alg.bipartite_projected_graph(s, top, weighted=True)
            theirs = nx.bipartite.weighted_projected_graph(g, top)
            self.assertEqual(
                sorted(wproj.edges()),
                sorted((min(u, v), max(u, v), d["weight"]) for u, v, d in theirs.edges(data=True)),
            )
        self.assertFalse(alg.is_bipartite(cg.from_edges([("a", "b"), ("b", "c"), ("c", "a")], directed=False)))
        two = cg.from_edges([("a", "b"), ("c", "d")], directed=False)
        with self.assertRaises(cg.InvalidValueError):
            alg.bipartite_sets(two)
        self.assertEqual(alg.bipartite_sets(two, ["a", "c"]), (["a", "c"], ["b", "d"]))

    def test_minimum_weight_full_matching(self) -> None:
        for seed in range(10):
            s, g, top = random_bipartite(seed, 5, 7, 22)
            bottom = [v for v in g if v not in top]
            best = None
            for perm in itertools.permutations(bottom, len(top)):
                if all(g.has_edge(a, b) for a, b in zip(top, perm, strict=True)):
                    cost = sum(g[a][b]["weight"] for a, b in zip(top, perm, strict=True))
                    best = cost if best is None else min(best, cost)
            if best is None:
                with self.assertRaises(cg.InvalidValueError):
                    alg.minimum_weight_full_matching(s, top)
                continue
            total, pairs = alg.minimum_weight_full_matching(s, top)
            self.assertEqual(total, best)
            self.assertEqual(len(pairs), len(top))
            self.assertEqual(sum(g[a][b]["weight"] for a, b in pairs), best)


@needs_networkx
class Cliques(OracleCase):
    def test_clique_prefixes(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 15, 52, directed=False, loops=True)
            expected = groups(nx.find_cliques(nx.Graph(g)))
            self.assertEqual(alg.find_cliques(s), expected)
            for limit in (0, 1, 10, len(expected), len(expected) + 1):
                self.assertEqual(alg.find_cliques(s, limit=limit), expected[:limit])

    def test_cliques(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 18, 70, directed=False, loops=True)
            simple = nx.Graph(g)
            simple.remove_edges_from(list(nx.selfloop_edges(simple)))
            self.assertEqual(alg.find_cliques(s), groups(nx.find_cliques(simple)))
            size = max(len(c) for c in nx.find_cliques(simple))
            self.assertEqual(alg.clique_number(s), size)
            clique = alg.max_clique(s)
            self.assertEqual(len(clique), size)
            self.assertTrue(all(simple.has_edge(a, b) for a, b in itertools.combinations(clique, 2)))
            self.assertEqual(alg.node_clique_number(s), nx.node_clique_number(simple))
        dense = cg.from_networkx(nx.relabel_nodes(nx.gnp_random_graph(45, 0.6, seed=3), str))
        self.assertEqual(alg.clique_number(dense), max(len(c) for c in nx.find_cliques(cg.to_networkx(dense))))
        # Hubs (sorted-list intersections by binary search), many triangles, dense graphs,
        # one big clique and isolated nodes.
        for s in (
            gen.barabasi_albert_graph(400, 4, seed=1),
            gen.powerlaw_cluster_graph(250, 4, 0.7, seed=2),
            dense,
            gen.complete_graph(7),
            cg.from_edges([("a", "b")], directed=False, nodes=["c"]),
        ):
            simple = cg.to_networkx(s)
            self.assertEqual(alg.find_cliques(s), groups(nx.find_cliques(simple)))
            self.assertEqual(alg.node_clique_number(s), nx.node_clique_number(simple))

    def test_coloring(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 20, 60, directed=False, loops=True)
            for strategy in ("largest_first", "saturation_largest_first"):
                self.assertEqual(alg.greedy_color(s, strategy), nx.greedy_color(g, strategy))
            for strategy in (
                "smallest_last",
                "independent_set",
                "random_sequential",
                "connected_sequential_bfs",
                "connected_sequential_dfs",
            ):
                coloring = alg.greedy_color(s, strategy)  # type: ignore[arg-type]
                self.assertTrue(alg.is_proper_coloring(s, coloring), strategy)
            small, sg = random_pair(seed, 9, 18, directed=False)
            k = alg.chromatic_number(small)
            self.assertTrue(alg.is_proper_coloring(small, alg.optimal_coloring(small)))
            self.assertEqual(max(alg.optimal_coloring(small).values(), default=-1) + 1, k)
            brute = next(
                c
                for c in range(1, 10)
                if any(
                    all(col[a] != col[b] for a, b in sg.edges())
                    for col in (
                        dict(zip(sorted(sg), t, strict=True)) for t in itertools.product(range(c), repeat=len(sg))
                    )
                )
            )
            self.assertEqual(k, brute)
        with self.assertRaises(cg.InvalidValueError):
            alg.greedy_color(s, "nonsense")  # type: ignore[arg-type]

    def test_covers(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 12, 22, directed=False)
            mis = alg.maximal_independent_set(s, seed=seed)
            self.assertTrue(alg.is_independent_set(s, mis))
            self.assertTrue(all(v in mis or any(u in mis for u in g[v]) for v in g))
            self.assertEqual(alg.maximal_independent_set(s, seed=seed), mis)
            best = max(
                (
                    c
                    for r in range(len(g) + 1)
                    for c in itertools.combinations(sorted(g), r)
                    if alg.is_independent_set(s, c)
                ),
                key=len,
            )
            self.assertEqual(len(alg.maximum_independent_set(s)), len(best))
            cover = alg.minimum_vertex_cover(s)
            self.assertTrue(alg.is_vertex_cover(s, cover))
            self.assertEqual(len(cover), len(g) - len(best))
            approx = alg.approximate_vertex_cover(s)
            self.assertEqual(approx, sorted(nx.approximation.min_weighted_vertex_cover(g)))
            self.assertLessEqual(len(approx), 2 * len(cover))
            dom = alg.dominating_set(s)
            self.assertTrue(alg.is_dominating_set(s, dom))
            self.assertTrue(nx.is_dominating_set(g, dom))
            # Reference greedy set cover (NetworkX >= 3.7 behaves the same).
            uncovered: set[str] = set(g)
            chosen: set[str] = set()
            while uncovered:
                pick = max(
                    sorted(set(g) - chosen), key=lambda v: (len(({v} | set(g[v])) & uncovered), -sorted(g).index(v))
                )
                chosen.add(pick)
                uncovered -= {pick} | set(g[pick])
            self.assertEqual(alg.approximate_dominating_set(s), sorted(chosen))
        with self.assertRaises(cg.InvalidValueError):
            alg.maximal_independent_set(cg.from_edges([("a", "b")], directed=False), ["a", "b"])


@needs_networkx
class Cohesion(OracleCase):
    def test_cores(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 25, 60, directed=directed)
            self.assertEqual(alg.core_number(s), nx.core_number(g))
            for k in (None, 1, 2, 3):
                self.assertEqual(alg.k_core(s, k), sorted(nx.k_core(g, k)))
                self.assertEqual(alg.k_shell(s, k), sorted(nx.k_shell(g, k)))
                self.assertEqual(alg.k_crust(s, k), sorted(nx.k_crust(g, k)))
                if not directed:
                    self.assertEqual(
                        alg.k_corona(s, k),
                        sorted(nx.k_corona(g, k))
                        if k is not None
                        else sorted(nx.k_corona(g, max(nx.core_number(g).values()))),
                    )
            if not directed:
                self.assertEqual(alg.onion_layers(s), nx.onion_layers(g))
                for k in (2, 3, 4):
                    want = nx.k_truss(g, k)
                    self.assertEqual(alg.k_truss(s, k), sorted(tuple(sorted(e)) for e in want.edges()))
        for k in (0, 1):
            with self.assertRaises(cg.InvalidValueError):
                alg.k_truss(gen.path_graph(2), k)
        self.assertEqual(alg.k_truss(gen.path_graph(2), 2), [("0", "1")])
        with self.assertRaises(cg.InvalidValueError):
            alg.core_number(cg.from_edges([("a", "a")], directed=False))

    def test_densest_subgraph(self) -> None:
        for seed in range(5):
            s, g = random_pair(seed, 11, 26, directed=False)
            best = max(
                g.subgraph(c).number_of_edges() / len(c)
                for r in range(1, len(g) + 1)
                for c in itertools.combinations(g, r)
            )
            d1, nodes1 = alg.densest_subgraph(s)
            self.assertAlmostEqual(d1, g.subgraph(nodes1).number_of_edges() / len(nodes1))
            self.assertGreaterEqual(d1, best / 2 - 1e-12)
            d50, _ = alg.densest_subgraph(s, iterations=50)
            self.assertGreaterEqual(d50, d1)
            self.assertLessEqual(d50, best + 1e-12)
            self.assertGreaterEqual(d50, best * 0.95)


@needs_networkx
class Flows(OracleCase):
    def test_maximum_flow_visits_the_smaller_neighbor_first(self) -> None:
        edges = [(u, v) for u, v in ("sa", "sb", "bc", "ac", "ct")]
        for order in (edges, edges[::-1]):
            s = cg.from_edges(order, directed=True)
            self.assertEqual(alg.maximum_flow(s, "s", "t"), (1, [("a", "c", 1), ("c", "t", 1), ("s", "a", 1)]))

    def test_flow_and_cut_together_choose_as_the_two_alone(self) -> None:
        # Unit capacities leave many maximum flows and minimum cuts to choose from.
        for seed, directed in itertools.product(range(20), (False, True)):
            s, g = random_pair(seed, 10, 22, directed=directed, wmax=1, loops=True)
            for src, dst in itertools.permutations(("n00", "n04", "n09"), 2):
                value, flows, cut = alg.maximum_flow_minimum_cut(s, src, dst)
                self.assertEqual(value, nx.maximum_flow_value(g, src, dst, capacity="weight"))
                self.assertEqual((value, flows), alg.maximum_flow(s, src, dst))
                self.assertEqual((value, cut), alg.minimum_cut(s, src, dst))
        with self.assertRaises(cg.InvalidValueError):
            alg.maximum_flow_minimum_cut(s, "n00", "n00")
        with self.assertRaises(cg.NodeNotFoundError):
            alg.maximum_flow_minimum_cut(s, "n00", "zz")

    def test_capacity_keys_that_normalize_to_the_same_edge(self) -> None:
        class Name(str):
            def __eq__(self, other: object) -> bool:
                return self is other

            __hash__ = str.__hash__

        entries = [(("a", "b"), 0), ((Name("a"), "b"), 1)]
        for directed in (False, True):
            s = cg.from_edges([("a", "b")], directed=directed)
            for demand in ({"a": -1, "b": 1}, {"a": 0, "b": 0}):
                for order in (entries, entries[::-1]):
                    caps = dict(order)
                    self.assertEqual(len(caps), 2)
                    for capacity in (caps, dict.fromkeys(caps, 1)):
                        with self.assertRaisesRegex(cg.InvalidValueError, "capacity"):
                            alg.min_cost_flow(s, demand, capacity)

    def test_max_flow_and_cuts(self) -> None:
        for seed, directed in itertools.product(range(8), (False, True)):
            s, g = random_pair(seed, 16, 45, directed=directed, wmax=20)
            for src, dst in (("n00", "n15"), ("n03", "n09")):
                value, flows = alg.maximum_flow(s, src, dst)
                want = nx.maximum_flow_value(g, src, dst, capacity="weight")
                self.assertEqual(value, want)
                self.assertEqual(alg.maximum_flow_value(s, src, dst), want)
                self.assertEqual(alg.minimum_cut_value(s, src, dst), want)
                net: dict[str, int] = {}
                for u, v, f in flows:
                    self.assertLessEqual(f, g[u][v]["weight"])
                    net[u] = net.get(u, 0) - f
                    net[v] = net.get(v, 0) + f
                self.assertTrue(all(x == 0 for k, x in net.items() if k not in (src, dst)))
                cut, (side, rest) = alg.minimum_cut(s, src, dst)
                self.assertEqual(cut, want)
                crossing = sum(
                    d["weight"]
                    for u, v, d in g.edges(data=True)
                    if (u in side) != (v in side) and (not directed or u in side)
                )
                self.assertEqual(crossing, want)
                self.assertEqual(sorted(side + rest), sorted(g))
                self.assertEqual(alg.maximum_flow_minimum_cut(s, src, dst), (value, flows, (side, rest)))
            self.assertEqual(alg.edge_connectivity(s), nx.edge_connectivity(g))
            self.assertEqual(alg.edge_connectivity(s, "n00", "n05"), nx.edge_connectivity(g, "n00", "n05"))
            self.assertEqual(len(alg.minimum_edge_cut(s, "n00", "n05")), nx.edge_connectivity(g, "n00", "n05"))
            if not directed:
                self.assertEqual(alg.node_connectivity(s), nx.node_connectivity(g))
        for seed in range(6):
            s, g = connected_pair(seed, 12, 14, directed=False)
            k = alg.node_connectivity(s)
            self.assertEqual(k, nx.node_connectivity(g))
            if not nx.is_isomorphic(g, nx.complete_graph(len(g))):
                node_cut = alg.minimum_node_cut(s)
                self.assertEqual(len(node_cut), k)
                h = g.copy()
                h.remove_nodes_from(node_cut)
                self.assertFalse(nx.is_connected(h))
            ecut = alg.minimum_edge_cut(s)
            self.assertEqual(len(ecut), nx.edge_connectivity(g))
            h = g.copy()
            h.remove_edges_from(ecut)
            self.assertFalse(nx.is_connected(h))
            for a, b in (("n00", "n05"), ("n02", "n09")):
                if not g.has_edge(a, b):
                    self.assertEqual(alg.node_connectivity(s, a, b), nx.node_connectivity(g, a, b))
                    self.assertEqual(len(alg.minimum_node_cut(s, a, b)), nx.node_connectivity(g, a, b))

    def test_cuts_need_two_nodes_apart(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c")], directed=False)
        for cut in (alg.edge_connectivity, alg.minimum_edge_cut, alg.node_connectivity, alg.minimum_node_cut):
            with (
                self.subTest(cut.__name__),
                self.assertRaisesRegex(cg.InvalidValueError, "source and sink must differ"),
            ):
                cut(s, "a", "a")
        with self.assertRaisesRegex(cg.InvalidValueError, "no node cut between adjacent nodes"):
            alg.minimum_node_cut(s, "a", "b")

    def test_directed_node_connectivity_brute_force(self) -> None:
        for seed in range(60):
            s, g = connected_pair(seed, 7, 8 + 8 * (seed % 4), directed=True)
            k = 0
            for r in range(len(g) - 1):
                if any(not nx.is_strongly_connected(g.subgraph(set(g) - set(c))) for c in itertools.combinations(g, r)):
                    k = r
                    break
            else:
                k = len(g) - 1
            self.assertEqual(alg.node_connectivity(s), k)
            if 0 < k < len(g) - 1:
                rest = set(g) - set(alg.minimum_node_cut(s))
                self.assertEqual(len(rest), len(g) - k)
                self.assertFalse(nx.is_strongly_connected(g.subgraph(rest)))

    def test_directed_node_connectivity_does_not_try_every_pair(self) -> None:
        nodes = [f"n{i:02}" for i in range(80)]
        edges = [(u, nodes[(i + step) % 80], 1) for i, u in enumerate(nodes) for step in (1, 2, 3)]
        times = []
        for directed in (False, True):
            s = cg.from_edges([*edges, *((v, u, 1) for u, v, _ in edges if directed)], directed=directed)
            start = time.perf_counter()
            self.assertEqual(alg.node_connectivity(s), 6)
            times.append(time.perf_counter() - start)
        self.assertLess(times[1], 0.5 + 10 * times[0])

    def test_global_cuts(self) -> None:
        for seed in range(8):
            s, g = connected_pair(seed, 14, 20, directed=False)
            value, (a, _) = alg.stoer_wagner(s)
            want, _ = nx.stoer_wagner(g)
            self.assertEqual(value, want)
            self.assertEqual(sum(d["weight"] for u, v, d in g.edges(data=True) if (u in a) != (v in a)), value)
            self.assertEqual(alg.stoer_wagner(s, weighted=False)[0], nx.stoer_wagner(nx.Graph(g.edges()))[0])
            tree = alg.gomory_hu_tree(s)
            t = nx.Graph()
            t.add_weighted_edges_from(tree)
            self.assertTrue(nx.is_tree(t))
            for x, y in itertools.combinations(sorted(g), 2):
                path = nx.shortest_path(t, x, y)
                self.assertEqual(
                    min(t[p][q]["weight"] for p, q in itertools.pairwise(path)),
                    nx.maximum_flow_value(g, x, y, capacity="weight"),
                )
        with self.assertRaises(cg.NotConnectedError):
            alg.stoer_wagner(cg.from_edges([("a", "b"), ("c", "d")], directed=False))

    def test_min_cost_flow(self) -> None:
        for seed, directed in itertools.product(range(6), (False, True)):
            s, g = connected_pair(seed, 10, 15, directed=directed)
            rng = random.Random(seed)
            supply, sink = rng.sample(sorted(g), 2)
            demand = {supply: -5, sink: 5}
            caps = {(u, v): rng.randint(2, 6) for u, v in g.edges()}
            h = nx.DiGraph() if directed else nx.Graph()
            for (u, v), c in caps.items():
                h.add_edge(u, v, weight=g[u][v]["weight"], capacity=c)
            for v in g:
                h.add_node(v, demand=demand.get(v, 0))
            try:
                want, _ = nx.network_simplex(h if directed else h.to_directed())
            except nx.NetworkXUnfeasible:
                with self.assertRaises(cg.InvalidValueError):
                    alg.min_cost_flow(s, demand, caps)
                continue
            cost, flows = alg.min_cost_flow(s, demand, caps)
            self.assertEqual(cost, want)
            self.assertEqual(sum(g[u][v]["weight"] * f for u, v, f in flows), cost)
            uncapped, _ = alg.min_cost_flow(s, demand)
            self.assertEqual(uncapped, 5 * nx.shortest_path_length(g, supply, sink, weight="weight"))

    def test_min_cost_flow_capacity_keys_name_edges(self) -> None:
        demand = {"0": -1, "2": 1}
        d = gen.path_graph(3, directed=True)
        flow = (2, [("0", "1", 1), ("1", "2", 1)])
        with self.assertRaises(cg.NodeNotFoundError):
            alg.min_cost_flow(d, demand, {("0", "x"): 0})
        for key in [("0", "2"), ("1", "0")]:
            with self.assertRaises(cg.EdgeNotFoundError):
                alg.min_cost_flow(d, demand, {key: 0})
        with self.assertRaises(cg.InvalidValueError):
            alg.min_cost_flow(d, demand, {("0", "1"): 0})
        self.assertEqual(alg.min_cost_flow(d, demand, {("0", "1"): 1}), flow)
        self.assertEqual(alg.min_cost_flow(d, demand, {}), flow)
        # Undirected keys work in either orientation, but not with two different capacities.
        u = gen.path_graph(3)
        self.assertEqual(alg.min_cost_flow(u, demand, {("1", "0"): 1, ("1", "2"): 1})[0], 2)
        self.assertEqual(alg.min_cost_flow(u, demand, {("1", "0"): 1, ("0", "1"): 1})[0], 2)
        with self.assertRaises(cg.InvalidValueError):
            alg.min_cost_flow(u, demand, {("1", "0"): 0})
        with self.assertRaises(cg.InvalidValueError):
            alg.min_cost_flow(u, demand, {("1", "0"): 1, ("0", "1"): 2})
        with self.assertRaises(cg.EdgeNotFoundError):
            alg.min_cost_flow(u, demand, {("2", "0"): 1})

    def test_cut_measures(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 16, 40, directed=directed, loops=True)
            S = names(16)[:6]
            T = names(16)[8:]
            # NetworkX's directed cut_size needs an explicit complement.
            rest = [v for v in g if v not in S]
            for weighted in (False, True):
                w = "weight" if weighted else None
                self.assertEqual(alg.cut_size(s, S, weighted=weighted), nx.cut_size(g, S, rest, weight=w))
                self.assertEqual(alg.cut_size(s, S, T, weighted=weighted), nx.cut_size(g, S, T, weight=w))
                self.assertEqual(alg.volume(s, S, weighted=weighted), nx.volume(g, S, weight=w))
                self.assertAlmostEqual(
                    alg.normalized_cut_size(s, S, weighted=weighted), nx.normalized_cut_size(g, S, rest, weight=w)
                )
                self.assertAlmostEqual(alg.conductance(s, S, weighted=weighted), nx.conductance(g, S, rest, weight=w))
                self.assertAlmostEqual(
                    alg.edge_expansion(s, S, weighted=weighted), nx.edge_expansion(g, S, rest, weight=w)
                )
                self.assertAlmostEqual(
                    alg.mixing_expansion(s, S, weighted=weighted), nx.mixing_expansion(g, S, rest, weight=w)
                )
            self.assertAlmostEqual(alg.node_expansion(s, S), nx.node_expansion(g, S))
            self.assertAlmostEqual(alg.boundary_expansion(s, S), nx.boundary_expansion(g, S))
            self.assertEqual(alg.node_boundary(s, S), sorted(nx.node_boundary(g, S)))
            self.assertEqual(alg.node_boundary(s, S, T), sorted(nx.node_boundary(g, S, T)))
            self.assertEqual(alg.edge_boundary(s, S), sorted(nx.edge_boundary(g, S)))


if __name__ == "__main__":
    unittest.main()
