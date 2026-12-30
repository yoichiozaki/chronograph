"""Oracle tests of chordal graphs, tree decompositions, traveling salesman tours, Hamiltonian
paths and tournaments (NetworkX's pure-Python implementations and brute force)."""

from __future__ import annotations

import itertools
import math
import pickle
import random
import sys
import unittest
from collections.abc import Callable
from fractions import Fraction
from typing import Any

import chronograph as cg
from _oracle import OracleCase, build, connected_pair, needs_networkx, nx, random_pair
from chronograph import algorithms as alg
from chronograph import generators as gen
from chronograph.typing import TspMethod


def nx_of(s: cg.Snapshot) -> Any:
    g = nx.DiGraph() if s.directed else nx.Graph()
    g.add_nodes_from(sorted(s.nodes()))
    g.add_weighted_edges_from(sorted(s.edges()))
    return g


def random_chordal(seed: int, n: int, k: int) -> cg.Snapshot:
    """A random partial k-tree made chordal: each new node joins a random clique of size <= k."""
    rng = random.Random(seed)
    nodes = [f"c{i:02}" for i in range(n)]
    cliques = [nodes[: min(k, n)]]
    edges = {(a, b) for a, b in itertools.combinations(nodes[: min(k, n)], 2)}
    for v in nodes[k:]:
        base = rng.choice(cliques)
        size = rng.randint(1, len(base))
        part = sorted(rng.sample(base, size))
        for u in part:
            edges.add((u, v))
        cliques.append([*part, v])
    s, _ = build(False, nodes, [(a, b, 1) for a, b in sorted(edges)])
    return s


def check_decomposition(
    case: unittest.TestCase, s: cg.Snapshot, result: tuple[int, list[list[str]], list[tuple[int, int]]]
) -> None:
    width, bags, tree = result
    case.assertEqual(width, max((len(b) for b in bags), default=0) - 1)
    case.assertEqual(len(tree), len(bags) - 1)
    seen = {0}
    adjacency: dict[int, set[int]] = {i: set() for i in range(len(bags))}
    for a, b in tree:
        adjacency[a].add(b)
        adjacency[b].add(a)
    stack = [0]
    while stack:
        x = stack.pop()
        for y in adjacency[x] - seen:
            seen.add(y)
            stack.append(y)
    case.assertEqual(len(seen), len(bags))
    for v in s.nodes():
        holding = {i for i, bag in enumerate(bags) if v in bag}
        case.assertTrue(holding, v)
        start = min(holding)
        reach = {start}
        stack = [start]
        while stack:
            x = stack.pop()
            for y in adjacency[x] & holding:
                if y not in reach:
                    reach.add(y)
                    stack.append(y)
        case.assertEqual(reach, holding, v)
    for u, v, _ in s.edges():
        if u != v:
            case.assertTrue(any(u in bag and v in bag for bag in bags), (u, v))


def brute_treewidth(s: cg.Snapshot) -> int:
    nodes = sorted(s.nodes())
    if not nodes:
        return -1
    best = len(nodes) - 1
    for order in itertools.permutations(nodes):
        adj = {v: {u for u, _ in s.neighbors(v) if u != v} for v in nodes}
        width = 0
        for v in order:
            nbrs = adj.pop(v)
            width = max(width, len(nbrs))
            for a in nbrs:
                adj[a] |= nbrs - {a}
                adj[a].discard(v)
            if width >= best:
                break
        best = min(best, width)
    return best


@needs_networkx
class ChordalTests(OracleCase):
    def test_chordality_matches_networkx(self) -> None:
        for seed in range(30):
            s, g = random_pair(seed, 9, 8 + seed % 12, directed=False)
            self.assertEqual(alg.is_chordal(s), nx.is_chordal(g), seed)
        for seed in range(8):
            s = random_chordal(seed, 20, 4)
            g = nx_of(s)
            self.assertTrue(alg.is_chordal(s))
            got = alg.chordal_graph_cliques(s)
            self.assertEqual(got, sorted(sorted(c) for c in nx.chordal_graph_cliques(g)))
            self.assertEqual(alg.chordal_graph_treewidth(s), nx.chordal_graph_treewidth(g))
        self.assertFalse(alg.is_chordal(gen.cycle_graph(5)))
        self.assertTrue(alg.is_chordal(gen.complete_graph(6)))
        with self.assertRaises(cg.InvalidValueError):
            alg.chordal_graph_cliques(gen.cycle_graph(4))
        with self.assertRaises(cg.GraphKindError):
            alg.is_chordal(gen.cycle_graph(4, directed=True))
        self.assertEqual(alg.chordal_graph_treewidth(gen.empty_graph(0)), -1)

    def test_minimal_triangulation_matches_networkx(self) -> None:
        for seed in range(15):
            s, g = random_pair(seed, 10, 14, directed=False)
            h, alpha = alg.complete_to_chordal_graph(s)
            self.assertTrue(alg.is_chordal(h))
            self.assertEqual(sorted(h.nodes()), sorted(s.nodes()))
            want_h, want_alpha = nx.complete_to_chordal_graph(g)
            self.assertEqual(
                {tuple(sorted((u, v))) for u, v, _ in h.edges()}, {tuple(sorted(e)) for e in want_h.edges()}
            )
            if not nx.is_chordal(g):
                self.assertEqual(alpha, want_alpha)
            self.assertEqual(sorted(alpha.values()), list(range(1, s.node_count + 1)))

    def test_tree_decompositions(self) -> None:
        for seed in range(12):
            s, g = random_pair(seed, 11, 18, directed=False)
            fill = alg.treewidth_min_fill_in(s)
            check_decomposition(self, s, fill)
            width, decomp = nx.approximation.treewidth_min_fill_in(g)
            self.assertEqual(fill[0], width)
            self.assertEqual(
                {frozenset((frozenset(fill[1][a]), frozenset(fill[1][b]))) for a, b in fill[2]},
                {frozenset(e) for e in decomp.edges()},
            )
            degree = alg.treewidth_min_degree(s)
            check_decomposition(self, s, degree)
            exact = alg.treewidth_exact(s)
            check_decomposition(self, s, exact)
            self.assertLessEqual(exact[0], min(fill[0], degree[0]))
        for seed in range(6):
            s, _ = random_pair(seed, 7, 10, directed=False)
            self.assertEqual(alg.treewidth_exact(s)[0], brute_treewidth(s))
        known = [
            (gen.path_graph(8), 1),
            (gen.cycle_graph(9), 2),
            (gen.complete_graph(6), 5),
            (gen.grid_2d_graph(3, 3), 3),
            (gen.petersen_graph(), 4),
        ]
        for s, width in known:
            self.assertEqual(alg.treewidth_exact(s)[0], width)
        self.assertEqual(alg.treewidth_min_degree(gen.empty_graph(0))[0], -1)
        with self.assertRaises(cg.InvalidValueError):
            alg.treewidth_exact(gen.cycle_graph(21))


def euclidean(seed: int, n: int) -> cg.Snapshot:
    rng = random.Random(seed)
    pts = {f"p{i:02}": (rng.random(), rng.random()) for i in range(n)}
    g = cg.Graph(directed=False)
    g.add_nodes(sorted(pts))
    for a, b in itertools.combinations(sorted(pts), 2):
        (x1, y1), (x2, y2) = pts[a], pts[b]
        g.add_edge(a, b, 1 + int(1000 * math.hypot(x1 - x2, y1 - y2)))
    return g.commit("points")


def tour_cost(s: cg.Snapshot, tour: list[str]) -> int:
    return alg.path_weight(s, tour)


class ToursOfCloseCosts(unittest.TestCase):
    def test_a_constant_on_every_cost_changes_no_seeded_tour(self) -> None:
        # Every tour of n nodes costs n times the constant more, so that no comparison of two may
        # change. Floats near 2**62 are 512 apart, far more than the costs differ by.
        methods: tuple[TspMethod, ...]
        methods = ("greedy", "two_opt", "simulated_annealing", "threshold_accepting", "exact")
        tours = set()
        for seed, directed in itertools.product(range(12), (False, True)):
            rng = random.Random(seed)
            nodes = [str(i) for i in range(7)]
            pairs = itertools.permutations(nodes, 2) if directed else itertools.combinations(nodes, 2)
            extra = [(u, v, rng.randrange(200)) for u, v in pairs]

            def plus(
                constant: int, extra: list[tuple[str, str, int]] = extra, directed: bool = directed
            ) -> cg.Snapshot:
                return cg.from_edges([(u, v, constant + w) for u, v, w in extra], directed=directed)

            # With 200 or more, no way around is shorter than an edge.
            near, far = plus(200), [plus(2**53 - 100), plus(2**62)]
            for method in methods:
                tour = alg.traveling_salesman_problem(near, method=method, seed=seed)
                tours.add(tuple(tour))
                for s in far:
                    with self.subTest(seed=seed, directed=directed, method=method):
                        self.assertEqual(alg.traveling_salesman_problem(s, method=method, seed=seed), tour)
        self.assertGreater(len(tours), 24)


@needs_networkx
class TspTests(OracleCase):
    def test_exact_and_heuristics_on_complete_graphs(self) -> None:
        for seed in range(6):
            s = euclidean(seed, 7)
            nodes = sorted(s.nodes())
            optimum = min(tour_cost(s, [nodes[0], *perm, nodes[0]]) for perm in itertools.permutations(nodes[1:]))
            exact = alg.traveling_salesman_problem(s, method="exact")
            self.assertEqual(tour_cost(s, exact), optimum)
            self.assertEqual(exact[0], exact[-1])
            self.assertEqual(sorted(exact[:-1]), nodes)
            chris = alg.christofides(s)
            self.assertEqual(sorted(chris[:-1]), nodes)
            self.assertLessEqual(tour_cost(s, chris), 1.5 * optimum)
            greedy = alg.greedy_tsp(s)
            self.assertEqual(greedy, nx.approximation.greedy_tsp(nx_of(s), source=nodes[0]))
            for method in ("greedy", "two_opt", "simulated_annealing", "threshold_accepting", "christofides"):
                route = alg.traveling_salesman_problem(s, method=method, seed=3)
                self.assertEqual(sorted(route[:-1]), nodes, method)
                self.assertGreaterEqual(tour_cost(s, route), optimum)
                if method != "christofides":
                    self.assertLessEqual(tour_cost(s, route), tour_cost(s, greedy), method)
            open_path = alg.traveling_salesman_problem(s, method="exact", cycle=False)
            best_path = min(tour_cost(s, list(p)) for p in itertools.permutations(nodes))
            self.assertEqual(tour_cost(s, open_path), best_path)
            two = alg.traveling_salesman_problem(s, method="two_opt", cycle=False)
            self.assertEqual(sorted(two), nodes)

    def test_routes_on_sparse_graphs(self) -> None:
        for seed in range(6):
            directed = seed % 2 == 1
            s, g = connected_pair(seed, 9, 8, directed=directed)
            chosen = sorted(s.nodes())[::2]
            methods: list[TspMethod] = ["greedy", "two_opt", "exact"]
            if not directed:
                methods.append("christofides")
            for method in methods:
                route = alg.traveling_salesman_problem(s, chosen, method=method)
                for a, b in itertools.pairwise(route):
                    self.assertTrue(s.has_edge(a, b), (method, a, b))
                self.assertEqual(route[0], route[-1])
                self.assertTrue(set(chosen) <= set(route))
            exact = tour_cost(s, alg.traveling_salesman_problem(s, chosen, method="exact"))
            if not directed:
                theirs = nx.approximation.traveling_salesman_problem(g, nodes=chosen)
                self.assertLessEqual(exact, nx.path_weight(g, theirs, "weight"))
            self.assertEqual(alg.path_weight(s, route), nx.path_weight(g, route, "weight"))
            self.assertEqual(alg.path_weight(s, route, weighted=False), len(route) - 1)
        with self.assertRaises(cg.NotConnectedError):
            alg.traveling_salesman_problem(cg.from_edges([("a", "b")], nodes=["c"], directed=False))
        with self.assertRaises(cg.GraphKindError):
            alg.traveling_salesman_problem(gen.complete_graph(4, directed=True), method="christofides")
        with self.assertRaises(cg.InvalidValueError):
            alg.traveling_salesman_problem(gen.complete_graph(4), method="nope")  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            alg.christofides(gen.path_graph(4))
        with self.assertRaises(cg.EdgeNotFoundError):
            alg.path_weight(gen.path_graph(4), ["0", "2"])
        self.assertEqual(alg.traveling_salesman_problem(gen.complete_graph(1)), ["0"])


def brute_hamiltonian(s: cg.Snapshot, cycle: bool) -> bool:
    nodes = sorted(s.nodes())
    for perm in itertools.permutations(nodes):
        seq = [*perm, perm[0]] if cycle else list(perm)
        if all(s.has_edge(a, b) and a != b for a, b in itertools.pairwise(seq)):
            if cycle and len(nodes) == 2 and not s.directed:
                continue
            return True
    return False


@needs_networkx
class HamiltonTests(OracleCase):
    def test_paths_and_cycles_match_brute_force(self) -> None:
        for seed in range(40):
            directed = seed % 2 == 0
            s, _ = random_pair(seed, 6, 6 + seed % 9, directed=directed)
            path = alg.hamiltonian_path(s)
            cycle = alg.hamiltonian_cycle(s)
            self.assertEqual(path is not None, brute_hamiltonian(s, False), seed)
            self.assertEqual(cycle is not None, brute_hamiltonian(s, True), seed)
            if path is not None:
                self.assertEqual(sorted(path), sorted(s.nodes()))
                for a, b in itertools.pairwise(path):
                    self.assertTrue(s.has_edge(a, b))
            if cycle is not None:
                self.assertEqual(cycle[0], cycle[-1])
                self.assertEqual(sorted(cycle[:-1]), sorted(s.nodes()))
                for a, b in itertools.pairwise(cycle):
                    self.assertTrue(s.has_edge(a, b))
        self.assertIsNone(alg.hamiltonian_cycle(gen.path_graph(2)))
        self.assertEqual(alg.hamiltonian_cycle(gen.cycle_graph(2, directed=True)), ["0", "1", "0"])
        self.assertEqual(alg.hamiltonian_path(gen.empty_graph(0)), [])
        with self.assertRaises(cg.InvalidValueError):
            alg.hamiltonian_path(gen.path_graph(23))

    def test_tournaments_match_networkx(self) -> None:
        for seed in range(10):
            t = gen.random_tournament(9, seed=seed)
            g = nx_of(t)
            self.assertTrue(alg.is_tournament(t))
            self.assertTrue(nx.tournament.is_tournament(g))
            # NetworkX's recursion picks nodes in set order on small subgraph views, so only
            # the defining property is compared.
            path = alg.tournament_hamiltonian_path(t)
            self.assertEqual(sorted(path), sorted(t.nodes()))
            for a, b in itertools.pairwise(path):
                self.assertTrue(t.has_edge(a, b))
            self.assertEqual(alg.score_sequence(t), nx.tournament.score_sequence(g))
        not_tournament = cg.from_edges([("a", "b"), ("b", "a")])
        self.assertFalse(alg.is_tournament(not_tournament))
        with self.assertRaises(cg.InvalidValueError):
            alg.tournament_hamiltonian_path(not_tournament)
        with self.assertRaises(cg.GraphKindError):
            alg.is_tournament(gen.complete_graph(3))


def acyclic_after(s: cg.Snapshot, removed: list[tuple[str, str]]) -> bool:
    gone = set(removed)
    edges = [(u, v) for u, v, _ in s.edges() if (u, v) not in gone]
    return alg.is_directed_acyclic_graph(cg.from_edges(edges, nodes=s.nodes()))


@needs_networkx
class FeedbackTests(OracleCase):
    def test_exact_matches_brute_force(self) -> None:
        for seed in range(25):
            s, _ = random_pair(seed, 6, 6 + seed % 8, directed=True, loops=seed % 4 == 0)
            for weighted in (False, True):
                exact = alg.feedback_arc_set(s, weighted=weighted, exact=True)
                heuristic = alg.feedback_arc_set(s, weighted=weighted)
                self.assertTrue(acyclic_after(s, exact))
                self.assertTrue(acyclic_after(s, heuristic))

                def cost(arcs: list[tuple[str, str]], s: cg.Snapshot = s, weighted: bool = weighted) -> int:
                    return sum(s.weight(u, v) if weighted else 1 for u, v in arcs)

                nodes = sorted(s.nodes())
                best = min(
                    sum(
                        (s.weight(u, v) if weighted else 1)
                        for u, v, _ in s.edges()
                        if u == v or order.index(u) > order.index(v)
                    )
                    for order in itertools.permutations(nodes)
                )
                self.assertEqual(cost(exact), best)
                self.assertGreaterEqual(cost(heuristic), best)
        with self.assertRaises(cg.GraphKindError):
            alg.feedback_arc_set(gen.cycle_graph(3))
        with self.assertRaises(cg.InvalidValueError):
            alg.feedback_arc_set(gen.complete_graph(21, directed=True), exact=True)
        self.assertEqual(alg.feedback_arc_set(gen.cycle_graph(4, directed=True), exact=True), [("3", "0")])


def degrees(s: cg.Snapshot) -> dict[str, tuple[int, int]]:
    return {v: (s.out_degree(v), s.in_degree(v)) for v in s.nodes()}


class SwapTests(unittest.TestCase):
    def test_double_edge_swaps_keep_degrees(self) -> None:
        s = gen.gnm_random_graph(30, 70, seed=3)
        swapped = alg.double_edge_swap(s, 40, max_tries=1000, seed=1)
        self.assertEqual(degrees(swapped), degrees(s))
        self.assertEqual(swapped.edge_count, s.edge_count)
        self.assertNotEqual({(u, v) for u, v, _ in swapped.edges()}, {(u, v) for u, v, _ in s.edges()})
        self.assertEqual(swapped.content_digest(), alg.double_edge_swap(s, 40, max_tries=1000, seed=1).content_digest())
        self.assertFalse(any(u == v for u, v, _ in swapped.edges()))
        with self.assertRaises(cg.ConvergenceError):
            alg.double_edge_swap(gen.complete_graph(5), 1, max_tries=50)
        with self.assertRaises(cg.InvalidValueError):
            alg.double_edge_swap(s, 10, max_tries=5)
        with self.assertRaises(cg.InvalidValueError):
            alg.double_edge_swap(gen.path_graph(3), 1)

    def test_connected_and_directed_swaps(self) -> None:
        s = gen.connected_caveman_graph(5, 5)
        swapped, kept = alg.connected_double_edge_swap(s, 60, seed=2)
        self.assertTrue(alg.is_connected(swapped))
        self.assertEqual(degrees(swapped), degrees(s))
        self.assertLessEqual(kept, 60)
        self.assertGreater(kept, 0)
        with self.assertRaises(cg.NotConnectedError):
            alg.connected_double_edge_swap(gen.caveman_graph(2, 4), 5)
        d = gen.gnp_random_graph(25, 0.2, seed=4, directed=True)
        swapped_d = alg.directed_edge_swap(d, nswap=20, max_tries=5000, seed=3)
        self.assertEqual(degrees(swapped_d), degrees(d))

    def test_reference_graphs_and_small_world_coefficients(self) -> None:
        s = gen.watts_strogatz_graph(60, 6, 0.1, seed=2)
        rand = alg.random_reference(s, niter=2, seed=1)
        lattice = alg.lattice_reference(s, niter=2, seed=1)
        for ref in (rand, lattice):
            self.assertEqual(degrees(ref), degrees(s))
            self.assertTrue(alg.is_connected(ref))
        self.assertGreater(alg.average_clustering(lattice), alg.average_clustering(rand))
        sig = alg.sigma(s, niter=2, nrand=3, seed=5)
        self.assertGreater(sig, 1.0)
        om = alg.omega(s, niter=2, nrand=3, seed=5)
        self.assertLess(abs(om), 0.6)
        random_graph = gen.gnm_random_graph(60, 180, seed=9)
        if alg.is_connected(random_graph):
            self.assertGreater(alg.omega(random_graph, niter=2, nrand=3, seed=5), om)
        self.assertEqual(alg.sigma(s, niter=2, nrand=3, seed=5), sig)


def count_colorings(s: cg.Snapshot, k: int) -> int:
    nodes = sorted(s.nodes())
    edges = [(u, v) for u, v, _ in s.edges()]
    total = 0
    for colors in itertools.product(range(k), repeat=len(nodes)):
        c = dict(zip(nodes, colors, strict=True))
        if all(c[u] != c[v] for u, v in edges):
            total += 1
    return total


def edge_subsets(s: cg.Snapshot) -> tuple[int, int]:
    """(number of forests, number of connected spanning subgraphs) by brute force."""
    nodes = sorted(s.nodes())
    edges = [(u, v) for u, v, _ in s.edges()]
    forests = connected = 0
    for r in range(len(edges) + 1):
        for subset in itertools.combinations(edges, r):
            sub = cg.from_edges(list(subset), nodes=nodes, directed=False)
            if alg.is_forest(sub):
                forests += 1
            if alg.is_connected(sub):
                connected += 1
    return forests, connected


@needs_networkx
class PolynomialTests(OracleCase):
    def test_known_tutte_polynomials(self) -> None:
        self.assertEqual(alg.tutte_polynomial(gen.path_graph(5)), {(4, 0): 1})
        self.assertEqual(alg.tutte_polynomial(gen.cycle_graph(4)), {(3, 0): 1, (2, 0): 1, (1, 0): 1, (0, 1): 1})
        self.assertEqual(
            alg.tutte_polynomial(gen.complete_graph(4)),
            {(3, 0): 1, (2, 0): 3, (1, 0): 2, (1, 1): 4, (0, 1): 2, (0, 2): 3, (0, 3): 1},
        )
        self.assertEqual(alg.tutte_polynomial(cg.from_edges([("a", "a")], directed=False)), {(0, 1): 1})

    def test_tutte_evaluations(self) -> None:
        for seed in range(8):
            s, _ = random_pair(seed, 6, 7 + seed % 3, directed=False)
            t = alg.tutte_polynomial(s)

            def at(x: int, y: int, t: dict[tuple[int, int], int] = t) -> int:
                return sum(c * x**i * y**j for (i, j), c in t.items())

            self.assertEqual(at(2, 2), 2**s.edge_count)
            forests, connected = edge_subsets(s)
            self.assertEqual(at(2, 1), forests)
            if alg.is_connected(s):
                self.assertEqual(at(1, 1), round(alg.number_of_spanning_trees(s)))
                self.assertEqual(at(1, 2), connected)

    def test_chromatic_polynomials(self) -> None:
        def value(coeffs: list[int], k: int) -> int:
            return sum(c * k**i for i, c in enumerate(coeffs))

        self.assertEqual(alg.chromatic_polynomial(gen.complete_graph(3)), [0, 2, -3, 1])
        self.assertEqual(alg.chromatic_polynomial(cg.from_edges([("a", "a")], directed=False)), [0])
        for seed in range(8):
            s, _ = random_pair(seed, 6, 6 + seed % 4, directed=False)
            coeffs = alg.chromatic_polynomial(s)
            for k in range(5):
                self.assertEqual(value(coeffs, k), count_colorings(s, k), (seed, k))
        with self.assertRaises(cg.GraphKindError):
            alg.tutte_polynomial(gen.cycle_graph(3, directed=True))

    def test_only_the_chromatic_polynomial_counts_self_loops(self) -> None:
        for loop, coefficients in ((False, [0, 1]), (True, [0])):
            g = cg.Graph(directed=False)
            g.add_node("a")
            if loop:
                g.add_edge("a", "a", 2)
            s = g.commit("one node")
            self.assertEqual(alg.chromatic_polynomial(s), coefficients)
            self.assertEqual(sum(coefficients), count_colorings(s, 1))
            self.assertEqual(alg.optimal_coloring(s), {"a": 0})
            self.assertEqual(alg.chromatic_number(s), 1)
            self.assertTrue(alg.is_proper_coloring(s, {"a": 0}))


def communicability_betweenness_reference(s: cg.Snapshot) -> dict[str, float]:
    """NetworkX's formula with exp(A) as a Taylor series (independent of the eigen solver)."""
    from test_alg_extra import matrix_exp

    nodes = sorted(s.nodes())
    n = len(nodes)
    a = [[1.0 if s.has_edge(u, v) else 0.0 for v in nodes] for u in nodes]
    full = matrix_exp(a)
    out = {}
    for r in range(n):
        cut = [[0.0 if r in (i, j) else a[i][j] for j in range(n)] for i in range(n)]
        without = matrix_exp(cut)
        out[nodes[r]] = sum(
            (full[p][q] - without[p][q]) / full[p][q] for p in range(n) for q in range(n) if p != q and r not in (p, q)
        )
    scale = 1 / ((n - 1) ** 2 - (n - 1))
    return {v: x * scale for v, x in out.items()}


@needs_networkx
class MiscTests(OracleCase):
    def test_markov_blanket(self) -> None:
        s = cg.from_edges([("a", "c"), ("b", "c"), ("c", "d"), ("e", "d"), ("d", "f"), ("x", "a")])
        self.assertEqual(alg.markov_blanket(s, "c"), ["a", "b", "d", "e"])
        self.assertEqual(alg.markov_blanket(s, "x"), ["a"])
        with self.assertRaises(cg.GraphKindError):
            alg.markov_blanket(gen.path_graph(3), "0")

    def test_max_weight_clique_matches_networkx(self) -> None:
        rng = random.Random(1)
        for seed in range(10):
            s, g = random_pair(seed, 14, 40, directed=False)
            weights = {v: rng.randint(0, 9) for v in s.nodes()}
            nx.set_node_attributes(g, weights, "w")
            clique, total = alg.max_weight_clique(s, weights)
            want_clique, want_total = nx.max_weight_clique(g, weight="w")
            self.assertEqual(total, want_total)
            self.assertEqual(sum(weights[v] for v in clique), total)
            self.assertTrue(all(s.has_edge(u, v) for u, v in itertools.combinations(clique, 2)))
            self.assertEqual(clique, sorted(want_clique))
            unit, size = alg.max_weight_clique(s)
            self.assertEqual(size, alg.clique_number(s))
            self.assertEqual(len(unit), size)
        with self.assertRaises(cg.InvalidValueError):
            alg.max_weight_clique(gen.path_graph(3), {"0": 1})

    def test_communicability_betweenness(self) -> None:
        for s in [gen.path_graph(5), gen.krackhardt_kite_graph(), gen.star_graph(4), gen.path_graph(14)]:
            self.assertClose(
                alg.communicability_betweenness_centrality(s), communicability_betweenness_reference(s), 1e-8
            )
        two = cg.from_edges([("a", "b"), ("b", "c"), ("x", "y"), ("y", "z")], directed=False)
        got = alg.communicability_betweenness_centrality(two)
        self.assertTrue(all(math.isfinite(x) for x in got.values()))
        self.assertGreater(got["b"], got["a"])
        # The ends of a long path communicate through tiny exp(A) entries; every share of walks
        # lies in [0, 1] and mirrored nodes score alike.
        n = 28
        got = alg.communicability_betweenness_centrality(gen.path_graph(n))
        for i in range(n):
            self.assertTrue(0 <= got[str(i)] <= 1, (i, got[str(i)]))
            self.assertAlmostEqual(got[str(i)], got[str(n - 1 - i)], places=12)
        self.assertGreater(got["0"], 0)
        self.assertGreater(got["13"], got["1"])

    def test_linear_sum_assignment(self) -> None:
        rng = random.Random(3)
        for rows, cols in ((4, 4), (3, 5), (5, 3), (1, 4), (6, 6)):
            cost = [[rng.randint(-5, 20) + rng.random() for _ in range(cols)] for _ in range(rows)]
            for maximize in (False, True):
                r, c = alg.linear_sum_assignment(cost, maximize=maximize)
                self.assertEqual(r, sorted(r))
                self.assertEqual(len(r), min(rows, cols))
                self.assertEqual(len(set(c)), len(c))
                got = sum(cost[i][j] for i, j in zip(r, c, strict=True))
                if rows <= cols:
                    options = (
                        sum(cost[i][j] for i, j in enumerate(p)) for p in itertools.permutations(range(cols), rows)
                    )
                else:
                    options = (
                        sum(cost[i][j] for j, i in enumerate(p)) for p in itertools.permutations(range(rows), cols)
                    )
                best = max(options) if maximize else min(options)
                self.assertAlmostEqual(got, best, places=9)
        self.assertEqual(alg.linear_sum_assignment([]), ([], []))
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_sum_assignment([[1.0, 2.0], [3.0]])
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_sum_assignment([[math.inf]])

    def test_linear_sum_assignment_compares_totals_exactly(self) -> None:
        # Costs were scaled down by a common factor, which rounded the small ones to 0.
        self.assertEqual(alg.linear_sum_assignment([[1e-30, 0.0, 1e308]]), ([0], [1]))
        self.assertEqual(alg.linear_sum_assignment([[-1e-30, 0.0, -1e308]], maximize=True), ([0], [1]))
        rng = random.Random(281)
        pool = [m * 2.0**e for e in (-1060, -500, -30, 0, 30, 500, 1020) for m in (-3, -1, 1, 2, 3)] + [0.0]
        for case in range(150):
            rows, cols = rng.randint(1, 4), rng.randint(1, 5)
            few = rng.sample(pool, 4)
            cost = [[rng.choice(few) + rng.choice([0.0, 1.0]) for _ in range(cols)] for _ in range(rows)]
            exact = [[Fraction(x) for x in row] for row in cost]
            for maximize in (False, True):
                with self.subTest(case=case, maximize=maximize):
                    r, c = alg.linear_sum_assignment(cost, maximize=maximize)
                    self.assertEqual((len(set(r)), len(set(c))), (min(rows, cols), min(rows, cols)))
                    short, long = sorted((rows, cols))
                    totals = (
                        sum(exact[i][j] if rows <= cols else exact[j][i] for i, j in enumerate(p))
                        for p in itertools.permutations(range(long), short)
                    )
                    best = max(totals) if maximize else min(totals)
                    self.assertEqual(sum(exact[i][j] for i, j in zip(r, c, strict=True)), best)

    def test_hyperanf_stays_cumulative_across_estimator_switch(self) -> None:
        nodes = sorted(map(str, range(20)))
        s = cg.from_edges([(nodes[0], u) for u in nodes[1:-1]] + [(nodes[1], nodes[-1])], directed=True)
        self.assertEqual(alg.neighborhood_function(s, exact=True), [20, 39, 40])
        counts = alg.neighborhood_function(s, log2m=4, seed=1549)
        self.assertEqual(counts, sorted(counts))
        self.assertGreaterEqual(alg.effective_diameter(s, alpha=1.0, log2m=4, seed=1549), 1.0)

    def test_neighborhood_function(self) -> None:
        for directed in (False, True):
            s = gen.gnp_random_graph(120, 0.03, seed=5, directed=directed)
            dist = alg.all_pairs_shortest_path_length(s, weighted=False)
            depth = max(d for row in dist.values() for d in row.values())
            want = [float(sum(1 for row in dist.values() for d in row.values() if d <= t)) for t in range(depth + 1)]
            self.assertEqual(alg.neighborhood_function(s, exact=True), want)
            approx = alg.neighborhood_function(s, log2m=10, seed=2)
            self.assertLessEqual(abs(len(approx) - len(want)), 2)
            self.assertLess(abs(approx[-1] - want[-1]) / want[-1], 0.15)
            pairs = sorted(d for row in dist.values() for d in row.values() if d > 0)
            if pairs:
                exact = alg.effective_diameter(s, 0.9, exact=True)
                self.assertGreaterEqual(exact, pairs[math.ceil(0.9 * len(pairs)) - 1] - 1)
                self.assertLessEqual(exact, pairs[math.ceil(0.9 * len(pairs)) - 1])
                self.assertLess(abs(alg.effective_diameter(s, seed=1) - exact), 1.0)
        self.assertEqual(alg.neighborhood_function(gen.path_graph(4), exact=True, max_distance=1), [4.0, 10.0])
        with self.assertRaises(cg.InvalidValueError):
            alg.neighborhood_function(gen.path_graph(3), log2m=3)
        functions: tuple[Callable[..., object], ...] = (alg.neighborhood_function, alg.effective_diameter)
        for f, log2m in itertools.product(functions, (0, 17)):
            with (
                self.subTest(f.__name__, log2m=log2m),
                self.assertRaisesRegex(cg.InvalidValueError, "log2m must be in"),
            ):
                f(gen.path_graph(3), exact=True, log2m=log2m)


@needs_networkx
class LeidenTests(OracleCase):
    def test_local_move_budget(self) -> None:
        # Two moves form the heavy pairs, then one move joins them after aggregation.
        path = cg.from_edges([("a", "b", 10), ("b", "c", 1), ("c", "d", 10)], directed=False)
        for method in (alg.louvain_communities, alg.leiden_communities):
            self.assertEqual(method(path, resolution=0, weighted=True, max_moves=3), [list("abcd")])
            for limit in (0, 2):
                with self.assertRaises(cg.ConvergenceError) as caught:
                    method(path, resolution=0, weighted=True, max_moves=limit)
                self.assertEqual(caught.exception.iterations, limit)
                so_far = [["a", "b"], ["c", "d"]] if limit else [[v] for v in "abcd"]
                self.assertEqual(caught.exception.best_communities, so_far)
                self.assertEqual(pickle.loads(pickle.dumps(caught.exception)).best_communities, so_far)
                self.assertIsNone(caught.exception.best_x)
            self.assertEqual(method(path, resolution=10, max_moves=0), [[v] for v in "abcd"])
            for invalid in (-1, 2**32):
                with self.assertRaisesRegex(cg.LimitExceededError, "max_moves"):
                    method(path, max_moves=invalid)
            for seed in range(10):
                s, _ = random_pair(seed, 20, 45, directed=False)
                expected = method(s, resolution=0.2, weighted=True, seed=seed)
                self.assertEqual(method(s, resolution=0.2, weighted=True, seed=seed, max_moves=500), expected)

    def test_partitions_are_valid_and_connected(self) -> None:
        cases = [gen.karate_club_graph(), gen.planted_partition_graph(5, 10, 0.5, 0.02, seed=1)]
        cases += [random_pair(seed, 40, 90, directed=False)[0] for seed in range(3)]
        for s in cases:
            for metric in ("cpm", "modularity"):
                for resolution in (0.05, 0.5, 1.0):
                    for max_level in (None, 1, 2):
                        parts = alg.leiden_communities(
                            s, metric=metric, resolution=resolution, max_level=max_level, seed=3, weighted=True
                        )
                        self.assertTrue(alg.is_partition(s, parts))
                        for part in parts:
                            self.assertTrue(nx.is_connected(nx_of(s).subgraph(part)), (metric, max_level, part))
                    parts = alg.leiden_communities(s, metric=metric, resolution=resolution, seed=3)
                    self.assertEqual(parts, alg.leiden_communities(s, metric=metric, resolution=resolution, seed=3))

    def test_articulation_fixtures_stay_connected(self) -> None:
        # Two disjoint edges joined only through "0", which local moving puts elsewhere: a
        # level-limited exit and an aggregation by unrefined communities once kept them as one
        # disconnected community.
        def fixture(leaves: str, bridge: int) -> cg.Snapshot:
            edges = [("a", "b", 4), ("c", "d", 4)] + [(v, "0", 6) for v in "abcd"]
            edges += [("0", "y", bridge)] + [(v, "y", 16) for v in leaves]
            return cg.from_edges(edges, directed=False)

        calls: list[tuple[cg.Snapshot, dict[str, Any]]] = [
            (fixture("efg", 25), {"seed": 5, "max_level": level}) for level in (1, 2, None)
        ]
        calls += [(fixture("efghi", 27), {"seed": 3867, "theta": 1e9})]
        calls += [(fixture("efghi", 27), {"seed": seed, "theta": 1e9}) for seed in range(40)]
        for s, options in calls:
            parts = alg.leiden_communities(s, weighted=True, **options)
            self.assertTrue(alg.is_partition(s, parts))
            for part in parts:
                self.assertTrue(nx.is_connected(nx_of(s).subgraph(part)), (options, part))

    def test_modularity_is_competitive(self) -> None:
        cases = [gen.karate_club_graph(), gen.planted_partition_graph(5, 10, 0.5, 0.02, seed=1)]
        cases += [random_pair(seed, 40, 90, directed=False)[0] for seed in range(3)]
        for s in cases:
            g = nx_of(s)
            ours = max(alg.modularity(s, alg.leiden_communities(s, metric="modularity", seed=x)) for x in range(5))
            louvain = max(alg.modularity(s, alg.louvain_communities(s, seed=x)) for x in range(5))
            try:
                theirs = max(
                    nx.community.modularity(
                        g, nx.community.leiden_communities(g, metric="modularity", weight=None, seed=x), weight=None
                    )
                    for x in range(5)
                )
            except NotImplementedError:  # NetworkX < 3.7 only dispatches Leiden to backends
                theirs = louvain
            self.assertGreaterEqual(ours, max(louvain, theirs) - 0.02)
        planted = gen.planted_partition_graph(4, 12, 0.8, 0.01, seed=2)
        self.assertEqual(len(alg.leiden_communities(planted, metric="modularity", seed=1)), 4)
        with self.assertRaises(cg.InvalidValueError):
            alg.leiden_communities(planted, metric="nope")  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            alg.leiden_communities(planted, theta=0.0)
        with self.assertRaises(cg.GraphKindError):
            alg.leiden_communities(gen.cycle_graph(3, directed=True))
        self.assertEqual(alg.leiden_communities(gen.empty_graph(3)), [["0"], ["1"], ["2"]])


def euler_ok(embedding: dict[str, list[str]]) -> bool:
    """Checks a rotation system with Euler's formula, component by component (faces traced
    with next(v -> w) = (w -> the neighbor of w counterclockwise from v))."""

    def ccw(w: str, v: str) -> str:
        order = embedding[w]
        return order[order.index(v) - 1]

    seen: set[str] = set()
    for start in embedding:
        if start in seen or not embedding[start]:
            seen.add(start)
            continue
        comp = {start}
        stack = [start]
        while stack:
            x = stack.pop()
            for y in embedding[x]:
                if y not in comp:
                    comp.add(y)
                    stack.append(y)
        seen |= comp
        half = [(v, w) for v in comp for w in embedding[v]]
        marked: set[tuple[str, str]] = set()
        faces = 0
        for h in half:
            if h in marked:
                continue
            faces += 1
            v, w = h
            while (v, w) not in marked:
                marked.add((v, w))
                v, w = w, ccw(w, v)
        if len(comp) - len(half) // 2 + faces != 2:
            return False
    return True


@needs_networkx
class PlanarityTests(OracleCase):
    def test_planarity_matches_networkx(self) -> None:
        for seed in range(60):
            n = 6 + seed % 7
            s, g = random_pair(seed, n, n + seed % (2 * n), directed=seed % 5 == 0, loops=seed % 7 == 0)
            planar, cert = alg.check_planarity(s)
            want_planar, want_cert = nx.check_planarity(g)
            self.assertEqual(planar, want_planar, seed)
            self.assertEqual(alg.is_planar(s), want_planar)
            if planar:
                assert isinstance(cert, dict)
                self.assertTrue(euler_ok(cert), seed)
                self.assertEqual(cert, want_cert.get_data())
            else:
                self.assertIsNone(cert)

    def test_kuratowski_subgraphs(self) -> None:
        cases = [gen.complete_graph(5), gen.complete_bipartite_graph(3, 3), gen.petersen_graph()]
        cases += [random_pair(seed, 10, 26, directed=False)[0] for seed in range(4)]
        for s in cases:
            if alg.is_planar(s):
                continue
            planar, edges = alg.check_planarity(s, counterexample=True)
            self.assertFalse(planar)
            assert isinstance(edges, list)
            want = nx.algorithms.planarity.get_counterexample(nx_of(s))
            self.assertEqual(sorted(edges), sorted(tuple(sorted(e)) for e in want.edges()))
            sub = cg.from_edges(edges, directed=False)
            self.assertFalse(alg.is_planar(sub))
            for e in edges:
                rest = cg.from_edges([x for x in edges if x != e], directed=False)
                self.assertTrue(alg.is_planar(rest))

    def test_known_graphs(self) -> None:
        self.assertTrue(alg.is_planar(gen.complete_graph(4)))
        self.assertFalse(alg.is_planar(gen.complete_graph(5)))
        self.assertTrue(alg.is_planar(gen.grid_2d_graph(5, 6)))
        self.assertTrue(alg.is_planar(gen.empty_graph(0)))
        planar, embedding = alg.check_planarity(gen.wheel_graph(7))
        self.assertTrue(planar)
        assert isinstance(embedding, dict)
        self.assertTrue(euler_ok(embedding))

    def test_disconnected_inputs_match_networkx(self) -> None:
        # Isolated nodes, single edges and random components side by side share the scratch
        # arrays of every phase of the left-right test.
        k5 = [(f"k{i}", f"k{j}", 1) for i in range(5) for j in range(i + 1, 5)]
        for seed in range(30):
            rng = random.Random(seed)
            nodes = [f"i{i:02}" for i in range(rng.randint(0, 12))]
            edges = [(f"e{i:02}a", f"e{i:02}b", 1) for i in range(rng.randint(0, 6))]
            for c in range(rng.randint(1, 4)):
                part = [f"c{c}{v:02}" for v in range(rng.randint(3, 9))]
                nodes += part
                edges += [(u, v, 1) for u, v in itertools.combinations(part, 2) if rng.random() < 0.5]
            if seed % 3 == 0:
                edges += k5
            s, g = build(False, nodes, edges)
            planar, cert = alg.check_planarity(s)
            want_planar, want_cert = nx.check_planarity(g)
            self.assertEqual(planar, want_planar, seed)
            self.assertEqual(alg.is_planar(s), want_planar, seed)
            if planar:
                self.assertEqual(cert, want_cert.get_data(), seed)
            else:
                planar, found = alg.check_planarity(s, counterexample=True)
                assert isinstance(found, list)
                want = nx.algorithms.planarity.get_counterexample(g)
                self.assertEqual(sorted(found), sorted(tuple(sorted(e)) for e in want.edges()), seed)


class LayoutTests(unittest.TestCase):
    def test_closed_form_layouts(self) -> None:
        s = gen.cycle_graph(6)
        pos = alg.circular_layout(s, scale=2.0, center=(1.0, -1.0))
        for i, v in enumerate(sorted(s.nodes())):
            angle = 2 * math.pi * i / 6
            self.assertAlmostEqual(pos[v][0], 1.0 + 2.0 * math.cos(angle), places=12)
            self.assertAlmostEqual(pos[v][1], -1.0 + 2.0 * math.sin(angle), places=12)
        self.assertEqual(alg.circular_layout(gen.empty_graph(1), center=(3.0, 4.0)), {"0": (3.0, 4.0)})
        shells = alg.shell_layout(gen.star_graph(4), [["0"], ["1", "2", "3", "4"]])
        self.assertEqual(shells["0"], (0.0, 0.0))
        for v in "1234":
            self.assertAlmostEqual(math.hypot(*shells[v]), 0.5, places=12)
        rnd = alg.random_layout(s, seed=4)
        self.assertEqual(rnd, alg.random_layout(s, seed=4))
        self.assertTrue(all(0 <= x < 1 and 0 <= y < 1 for x, y in rnd.values()))
        bip = alg.bipartite_layout(gen.complete_bipartite_graph(2, 3), ["0", "1"])
        self.assertEqual(len({round(bip[v][0], 9) for v in ["0", "1"]}), 1)
        self.assertEqual(len({round(bip[v][0], 9) for v in ["2", "3", "4"]}), 1)
        self.assertLess(bip["0"][0], bip["2"][0])
        horizontal = alg.bipartite_layout(gen.complete_bipartite_graph(2, 3), ["0", "1"], align="horizontal")
        self.assertAlmostEqual(horizontal["0"][1], bip["0"][0])
        multi = alg.multipartite_layout(gen.path_graph(5), {2: ["4"], 0: ["0", "1"], 1: ["2", "3"]})
        self.assertLess(multi["0"][0], multi["2"][0])
        self.assertLess(multi["2"][0], multi["4"][0])
        self.assertAlmostEqual(max(abs(c) for p in multi.values() for c in p), 1.0)
        spiral = alg.spiral_layout(gen.path_graph(5))
        self.assertAlmostEqual(max(abs(c) for p in spiral.values() for c in p), 1.0)
        self.assertEqual(len(alg.spiral_layout(gen.path_graph(9), equidistant=True)), 9)
        with self.assertRaises(cg.InvalidValueError):
            alg.bipartite_layout(gen.path_graph(3), ["0"], align="diagonal")  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            alg.multipartite_layout(gen.path_graph(3), {0: ["0"], 1: ["0"]})

    def test_layouts_are_finite_or_an_error(self) -> None:
        s = gen.path_graph(4)
        scaled: list[Callable[..., dict[str, tuple[float, float]]]] = [
            alg.circular_layout,
            alg.shell_layout,
            alg.spring_layout,
            alg.kamada_kawai_layout,
            alg.spectral_layout,
            alg.spiral_layout,
            lambda s, **kw: alg.bipartite_layout(s, ["0", "1"], **kw),
            lambda s, **kw: alg.multipartite_layout(s, {0: ["0", "1"], 1: ["2", "3"]}, **kw),
        ]
        for layout in scaled:
            for scale in (1e308, sys.float_info.max):
                coordinates = [c for p in layout(s, scale=scale).values() for c in p]
                self.assertTrue(all(math.isfinite(c) for c in coordinates))
                self.assertAlmostEqual(max(abs(c) for c in coordinates) / scale, 1.0)
        pair = alg.spectral_layout(gen.path_graph(2), scale=1e308)
        self.assertEqual(pair, {"0": (-1e308, 0.0), "1": (1e308, 0.0)})
        with self.assertRaisesRegex(cg.InvalidValueError, "beyond the floating-point range"):
            alg.circular_layout(s, scale=1e308, center=(1e308, 0.0))
        for bad in (math.nan, math.inf, -math.inf):
            for layout in scaled:
                with self.assertRaisesRegex(cg.InvalidValueError, "scale must be finite"):
                    layout(s, scale=bad)
                for center in ((bad, 0.0), (0.0, bad)):
                    with self.assertRaisesRegex(cg.InvalidValueError, "center must be finite"):
                        layout(s, center=center)
            others: list[tuple[Callable[..., object], dict[str, object]]] = [
                (alg.random_layout, {"center": (0.0, bad)}),
                (alg.shell_layout, {"rotate": bad}),
                (alg.bipartite_layout, {"nodes": ["0"], "aspect_ratio": bad}),
            ]
            for other, parameters in others:
                with self.assertRaises(cg.InvalidValueError):
                    other(s, **parameters)

    def test_extreme_shell_and_spiral_parameters(self) -> None:
        s = gen.empty_graph(4)
        pos = alg.shell_layout(s, [["0", "1"], ["2"], ["3"]], scale=sys.float_info.max, rotate=0.0)
        self.assertEqual(pos["3"], (sys.float_info.max, 0.0))
        pair = gen.empty_graph(2)
        for angle in (1e20, 1e308):
            pos = alg.shell_layout(pair, rotate=angle)
            for u, sign in (("0", 1), ("1", -1)):
                self.assertAlmostEqual(pos[u][0], sign * math.cos(angle))
                self.assertAlmostEqual(pos[u][1], sign * math.sin(angle))
            pos = alg.shell_layout(pair, [["0"], ["1"]], rotate=angle)
            self.assertAlmostEqual(pos["1"][0], math.cos(angle) ** 2 - 0.5)
            self.assertAlmostEqual(pos["1"][1], math.sin(angle) * math.cos(angle))
            spiral = alg.spiral_layout(s, resolution=angle)
            self.assertEqual(len(set(spiral.values())), 4)

    def test_force_directed_layouts_separate_communities(self) -> None:
        g = cg.Graph(directed=False)
        for side in "ab":
            g.add_nodes([f"{side}{i}" for i in range(6)])
            g.add_edges([(f"{side}{i}", f"{side}{j}", 1) for i in range(6) for j in range(i + 1, 6)])
        g.add_edge("a0", "b0", 1)
        s = g.commit("two cliques")

        def spread(pos: dict[str, tuple[float, float]], group: str) -> tuple[float, float]:
            pts = [p for v, p in pos.items() if v.startswith(group)]
            return (sum(x for x, _ in pts) / len(pts), sum(y for _, y in pts) / len(pts))

        for pos in (alg.spring_layout(s, seed=1), alg.kamada_kawai_layout(s)):
            self.assertEqual(set(pos), set(s.nodes()))
            self.assertLessEqual(max(abs(c) for p in pos.values() for c in p), 1.0 + 1e-9)
            ca, cb = spread(pos, "a"), spread(pos, "b")
            between = math.dist(ca, cb)
            within = max(math.dist(p, ca) for v, p in pos.items() if v.startswith("a"))
            self.assertGreater(between, within)
        # The spectral x axis is the Fiedler vector, which splits the two cliques.
        spectral = alg.spectral_layout(s)
        signs = {v: x > 0 for v, (x, _) in spectral.items()}
        self.assertEqual(len({signs[f"a{i}"] for i in range(6)}), 1)
        self.assertEqual(len({signs[f"b{i}"] for i in range(6)}), 1)
        self.assertNotEqual(signs["a1"], signs["b1"])
        self.assertEqual(alg.spring_layout(s, seed=1), alg.spring_layout(s, seed=1))

    def test_kamada_kawai_reproduces_distances(self) -> None:
        s = gen.path_graph(6)
        pos = alg.kamada_kawai_layout(s, scale=5.0)
        gaps = [math.dist(pos[str(i)], pos[str(i + 1)]) for i in range(5)]
        self.assertLess(max(gaps) - min(gaps), 0.05 * max(gaps))
        self.assertAlmostEqual(math.dist(pos["0"], pos["5"]), sum(gaps), delta=0.02 * sum(gaps))
        spectral = alg.spectral_layout(gen.path_graph(7))
        xs = [spectral[str(i)][0] for i in range(7)]
        self.assertTrue(xs == sorted(xs) or xs == sorted(xs, reverse=True))

    def test_kamada_kawai_puts_nodes_at_distance_zero_in_one_place(self) -> None:
        joined = [("a", "b", 0), ("b", "c", 0), ("c", "d", 3), ("d", "e", 4), ("d", "f", 0), ("e", "g", 0)]
        s = cg.from_edges(joined, nodes="h", directed=False)
        pos = alg.kamada_kawai_layout(s, iterations=1_000)
        self.assertEqual(
            [{v for v in pos if pos[v] == pos[u]} for u in "adeh"], [set("abc"), set("df"), set("eg"), {"h"}]
        )
        # Three places in a row, and h at the largest distance plus one from all of them.
        self.assertAlmostEqual(math.dist(pos["a"], pos["d"]) / math.dist(pos["d"], pos["e"]), 3 / 4, delta=0.1)
        self.assertEqual(len(set(alg.kamada_kawai_layout(s, weighted=False).values())), 8)
        together = cg.from_edges([("a", "b", 0), ("b", "c", 0)], directed=False)
        self.assertEqual(set(alg.kamada_kawai_layout(together, center=(2.0, 3.0)).values()), {(2.0, 3.0)})

    def test_kamada_kawai_takes_arcs_in_both_directions(self) -> None:
        arcs = cg.from_edges([("a", "b", 5), ("b", "a", 2), ("b", "c", 1), ("d", "c", 3), ("d", "a", 4)])
        roads = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("c", "d", 3), ("a", "d", 4)], directed=False)
        self.assertEqual(alg.kamada_kawai_layout(arcs), alg.kamada_kawai_layout(roads))


if __name__ == "__main__":
    unittest.main()
