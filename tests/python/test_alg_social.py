"""Oracle tests of social network measures, node classification and random walks.

NetworkX (pure-Python code paths) is the oracle for the triadic census, structural holes and
PageRank. Label propagation and approximate personalized PageRank, whose NetworkX versions
need SciPy or do not exist, are checked against exact linear algebra and their error bounds.
"""

from __future__ import annotations

import itertools
import math
import random
import unittest
from collections import Counter
from typing import Any

import chronograph as cg
from _oracle import OracleCase, needs_networkx, nx, random_pair
from chronograph import algorithms as alg
from chronograph import generators as gen


def two_cliques(k: int) -> cg.Snapshot:
    """Two k-cliques a0..a{k-1} and b0..b{k-1} joined by the edge a0 - b0."""
    g = cg.Graph(directed=False)
    for side in "ab":
        g.add_nodes([f"{side}{i}" for i in range(k)])
        g.add_edges([(f"{side}{i}", f"{side}{j}", 1) for i in range(k) for j in range(i + 1, k)])
    g.add_edge("a0", "b0", 1)
    return g.commit("two cliques")


@needs_networkx
class SocialTests(OracleCase):
    def test_triadic_census_matches_networkx(self) -> None:
        for seed in range(10):
            s, g = random_pair(seed, 14, 10 + 6 * seed, directed=True, loops=seed % 2 == 0)
            self.assertEqual(alg.triadic_census(s), nx.triadic_census(g))
        self.assertEqual(sum(alg.triadic_census(gen.empty_graph(2, directed=True)).values()), 0)
        with self.assertRaises(cg.GraphKindError):
            alg.triadic_census(gen.cycle_graph(4))

    def test_structural_holes_match_networkx(self) -> None:
        for seed in range(8):
            directed = seed % 2 == 1
            s, g = random_pair(seed, 16, 40, directed=directed)
            for weighted in (False, True):
                w = "weight" if weighted else None
                got_c = alg.constraint(s, weighted=weighted)
                got_e = alg.effective_size(s, weighted=weighted)
                # Naming the nodes keeps NetworkX on its pure-Python path. For all nodes it takes a
                # sparse-matrix path when SciPy is installed, and that of effective_size gives wrong
                # values up to NetworkX 3.7 (networkx/networkx#8906).
                want_c = nx.constraint(g, nodes=list(g), weight=w)
                want_e = nx.effective_size(g, nodes=list(g), weight=w)
                for v in g:
                    # NetworkX's pure-Python path gives NaN to a directed node without
                    # successors; chronograph only to nodes without any neighbor.
                    if directed and g.out_degree(v) == 0 and g.in_degree(v) > 0:
                        self.assertFalse(math.isnan(got_c[v]))
                        continue
                    for got, want in ((got_c[v], want_c[v]), (got_e[v], want_e[v])):
                        if math.isnan(want):
                            self.assertTrue(math.isnan(got), v)
                        else:
                            self.assertAlmostEqual(got, want, places=10)
                nodes = sorted(g)[:4]
                self.assertEqual(sorted(alg.constraint(s, nodes, weighted=weighted)), nodes)
                for u, v in itertools.product(nodes, repeat=2):
                    self.assertAlmostEqual(
                        alg.local_constraint(s, u, v, weighted=weighted),
                        nx.local_constraint(g, u, v, weight=w),
                        places=12,
                    )

    def test_self_loops_are_ignored(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "a", 5)])
        looped = g.commit("loop")
        plain = cg.from_edges([("a", "b"), ("b", "c")], directed=False)
        self.assertEqual(alg.constraint(looped), alg.constraint(plain))
        self.assertEqual(alg.effective_size(looped, weighted=True), alg.effective_size(plain, weighted=True))
        lonely = cg.from_edges([("x", "x")], directed=False)
        self.assertTrue(math.isnan(alg.constraint(lonely)["x"]))


def exact_harmonic(s: cg.Snapshot, labels: dict[str, str], weighted: bool) -> dict[str, dict[str, float]]:
    """Harmonic class scores of the unlabeled nodes by Gaussian elimination: each unlabeled
    node's score is the weighted average of its neighbors' scores (labeled nodes fixed at 1
    for their class)."""
    nodes = sorted(s.nodes())
    free = [v for v in nodes if v not in labels]
    index = {v: i for i, v in enumerate(free)}
    classes = sorted(set(labels.values()))
    n = len(free)
    a = [[0.0] * n for _ in range(n)]
    b = [[0.0] * len(classes) for _ in range(n)]
    for v in free:
        i = index[v]
        nbrs = s.neighbors(v)
        degree = sum((w if weighted else 1) for _, w in nbrs)
        a[i][i] += degree
        for u, w in nbrs:
            x = w if weighted else 1
            if u in index:
                a[i][index[u]] -= x
            else:
                b[i][classes.index(labels[u])] += x
    for col in range(n):
        pivot = max(range(col, n), key=lambda r: abs(a[r][col]))
        a[col], a[pivot] = a[pivot], a[col]
        b[col], b[pivot] = b[pivot], b[col]
        for r in range(n):
            if r != col:
                f = a[r][col] / a[col][col]
                a[r] = [x - f * y for x, y in zip(a[r], a[col], strict=True)]
                b[r] = [x - f * y for x, y in zip(b[r], b[col], strict=True)]
    return {v: {c: b[index[v]][k] / a[index[v]][index[v]] for k, c in enumerate(classes)} for v in free}


class ClassificationTests(unittest.TestCase):
    def test_two_communities(self) -> None:
        s = two_cliques(5)
        labels = {"a3": "left", "b2": "right"}
        for result in (alg.harmonic_function(s, labels), alg.local_and_global_consistency(s, labels)):
            self.assertEqual({v for v, c in result.items() if c == "left"}, {f"a{i}" for i in range(5)})
            self.assertEqual({v for v, c in result.items() if c == "right"}, {f"b{i}" for i in range(5)})

    def test_labels_keep_their_objects(self) -> None:
        s = two_cliques(3)
        result = alg.harmonic_function(s, {"a1": 10, "b1": (2, "x")})
        self.assertEqual(result["a2"], 10)
        self.assertEqual(result["b2"], (2, "x"))

    def test_equal_labels_are_represented_by_the_smallest_node(self) -> None:
        s = gen.empty_graph(2)
        for classifier in (alg.harmonic_function, alg.local_and_global_consistency):
            for first, second in ((1, True), (True, 1)):
                for labels in ({"0": first, "1": second}, {"1": second, "0": first}):
                    result = classifier(s, labels)
                    self.assertEqual([type(result[v]) for v in ("0", "1")], [type(first)] * 2, labels)

    def test_labels_are_read_once_and_their_errors_come_through(self) -> None:
        class Refused(Exception):
            pass

        class Label:
            def __init__(self, fails: str) -> None:
                self.fails = fails

            def __hash__(self) -> int:
                if self.fails == "hash":
                    raise Refused
                return 1

            def __eq__(self, other: object) -> bool:
                raise Refused

        class Labels(dict[str, Any]):
            reads = 0

            def items(self) -> Any:
                self.reads += 1
                return super().items()

        s = gen.path_graph(3)
        for function in (
            alg.harmonic_function,
            alg.local_and_global_consistency,
            alg.attribute_assortativity_coefficient,
        ):
            with self.subTest(function.__name__):
                labels = Labels({"0": "x", "1": "y"})
                function(s, labels)
                self.assertEqual(labels.reads, 1)
                with self.assertRaises(Refused):
                    function(s, {"0": Label("hash")})
                with self.assertRaises(Refused):
                    function(s, {"0": Label("eq"), "1": Label("eq")})

    def test_labels_hold_from_the_first_round_on(self) -> None:
        s = gen.empty_graph(2)
        for classifier in (alg.harmonic_function, alg.local_and_global_consistency):
            self.assertEqual(classifier(s, {"0": 0, "1": 1}, max_iter=0), {"0": 0, "1": 0})
            self.assertEqual(classifier(s, {"0": 0, "1": 1}, max_iter=1), {"0": 0, "1": 1})

    def test_harmonic_function_converges_to_the_exact_solution(self) -> None:
        rng = random.Random(3)
        for seed in range(6):
            g = cg.Graph(directed=False)
            nodes = [f"v{i:02}" for i in range(18)]
            g.add_nodes(nodes)
            for i in range(1, 18):
                g.add_edge(nodes[i], nodes[rng.randrange(i)], rng.randint(1, 5))
            for _ in range(12):
                u, v = rng.sample(nodes, 2)
                if not g.has_edge(u, v):
                    g.add_edge(u, v, rng.randint(1, 5))
            s = g.commit(f"tree {seed}")
            labels = {nodes[i]: "xyz"[i % 3] for i in rng.sample(range(18), 5)}
            for weighted in (False, True):
                got = alg.harmonic_function(s, labels, max_iter=3000, weighted=weighted)
                exact = exact_harmonic(s, labels, weighted)
                for v, label in labels.items():
                    self.assertEqual(got[v], label)
                for v, scores in exact.items():
                    ranked = sorted(scores.values(), reverse=True)
                    if ranked[0] - ranked[1] > 1e-6:
                        self.assertEqual(got[v], max(scores, key=lambda c: scores[c]), (seed, v))

    def test_errors(self) -> None:
        s = two_cliques(3)
        with self.assertRaises(cg.InvalidValueError):
            alg.harmonic_function(s, {})
        with self.assertRaises(cg.NodeNotFoundError):
            alg.harmonic_function(s, {"zz": 1})
        with self.assertRaises(cg.GraphKindError):
            alg.harmonic_function(gen.path_graph(3, directed=True), {"0": 1})
        with self.assertRaises(cg.InvalidValueError):
            alg.local_and_global_consistency(s, {"a0": 1}, alpha=1.5)


@needs_networkx
class PageRankTests(OracleCase):
    def test_matches_networkx_power_iteration(self) -> None:
        from networkx.algorithms.link_analysis.pagerank_alg import _pagerank_python

        for seed in range(8):
            directed = seed % 2 == 0
            s, g = random_pair(seed, 25, 60, directed=directed, loops=seed % 3 == 0)
            unit = g.copy()
            for _, _, d in unit.edges(data=True):
                d["weight"] = 1
            rng = random.Random(seed)
            some = sorted(g)[:5]
            personalization = {v: rng.random() + 0.1 for v in some}
            dangling = {v: rng.random() + 0.1 for v in sorted(g)[-4:]}
            for weighted, h in ((False, unit), (True, g)):
                self.assertClose(alg.personalized_pagerank(s, weighted=weighted), _pagerank_python(h), 1e-12)
                self.assertClose(
                    alg.personalized_pagerank(s, personalization, alpha=0.7, weighted=weighted),
                    _pagerank_python(h, alpha=0.7, personalization=personalization),
                    1e-12,
                )
                self.assertClose(
                    alg.personalized_pagerank(s, personalization, dangling=dangling, tol=1e-9, weighted=weighted),
                    _pagerank_python(h, personalization=personalization, dangling=dangling, tol=1e-9),
                    1e-12,
                )
        with self.assertRaises(cg.ConvergenceError):
            alg.personalized_pagerank(gen.cycle_graph(5, directed=True), {"0": 1}, max_iter=2, tol=0.0)
        self.assertEqual(alg.personalized_pagerank(gen.empty_graph(0)), {})
        with self.assertRaises(cg.InvalidValueError):
            alg.personalized_pagerank(gen.path_graph(3), {"0": 0.0})
        with self.assertRaises(cg.InvalidValueError):
            alg.personalized_pagerank(gen.path_graph(3), {"0": -1.0})


def lazy_ppr(s: cg.Snapshot, seeds: list[str], alpha: float, weighted: bool) -> dict[str, float]:
    """PageRank of the lazy walk (I + D^-1 A) / 2 teleporting to the seeds, by power iteration
    (self-loops counted twice, as in the degree)."""
    nodes = sorted(s.nodes())
    rows: dict[str, list[tuple[str, float]]] = {}
    for v in nodes:
        rows[v] = [(u, (2.0 if u == v else 1.0) * (w if weighted else 1)) for u, w in s.neighbors(v)]
    degree = {v: sum(w for _, w in rows[v]) for v in nodes}
    start = {v: (1 / len(seeds) if v in seeds else 0.0) for v in nodes}
    x = dict(start)
    for _ in range(5000):
        nxt = {v: alpha * start[v] for v in nodes}
        for v in nodes:
            if degree[v] == 0:
                nxt[v] += (1 - alpha) * x[v]
                continue
            nxt[v] += (1 - alpha) * x[v] / 2
            for u, w in rows[v]:
                nxt[u] += (1 - alpha) * x[v] / 2 * w / degree[v]
        if sum(abs(nxt[v] - x[v]) for v in nodes) < 1e-15:
            x = nxt
            break
        x = nxt
    return x


class WalkTests(unittest.TestCase):
    def test_random_walks_follow_edges(self) -> None:
        s = gen.gnp_random_graph(30, 0.15, seed=2, directed=True)
        walks = alg.random_walks(s, 10, walks_per_node=3, seed=5)
        self.assertEqual(len(walks), 90)
        self.assertEqual([w[0] for w in walks[:30]], sorted(s.nodes()))
        for walk in walks:
            self.assertLessEqual(len(walk), 10)
            for a, b in itertools.pairwise(walk):
                self.assertTrue(s.has_edge(a, b))
            if len(walk) < 10:
                self.assertEqual(s.out_degree(walk[-1]), 0)
        self.assertEqual(walks, alg.random_walks(s, 10, walks_per_node=3, seed=5))
        self.assertNotEqual(walks, alg.random_walks(s, 10, walks_per_node=3, seed=6))
        self.assertEqual(alg.random_walks(s, 4, start=["3", "1"], seed=1)[0][0], "3")
        self.assertEqual(alg.random_walks(s, 0, start=["3"]), [[]])

    def test_weighted_walks_follow_weights(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["c", "x", "y", "z"])
        g.add_edges([("c", "x", 1), ("c", "y", 3), ("c", "z", 0)])
        s = g.commit("star")
        walks = alg.random_walks(s, 2, walks_per_node=4000, start=["c"], seed=9, weighted=True)
        counts = Counter(w[1] for w in walks)
        self.assertEqual(counts["z"], 0)
        self.assertAlmostEqual(counts["y"] / 4000, 0.75, delta=0.03)
        uniform = Counter(w[1] for w in alg.random_walks(s, 2, walks_per_node=3000, start=["c"], seed=9))
        self.assertAlmostEqual(uniform["z"] / 3000, 1 / 3, delta=0.03)

    def test_node2vec_bias(self) -> None:
        s = gen.star_graph(5)
        walks = alg.node2vec_walks(s, 3, walks_per_node=3000, p=0.25, q=4.0, start=["1"], seed=4)
        back = sum(1 for w in walks if w[2] == "1") / len(walks)
        self.assertAlmostEqual(back, 4 / (4 + 4 * 0.25), delta=0.03)
        for walk in walks:
            for a, b in itertools.pairwise(walk):
                self.assertTrue(s.has_edge(a, b))
        plain = alg.node2vec_walks(s, 3, walks_per_node=3000, start=["1"], seed=4)
        self.assertAlmostEqual(sum(1 for w in plain if w[2] == "1") / 3000, 1 / 5, delta=0.03)
        with self.assertRaises(cg.InvalidValueError):
            alg.node2vec_walks(s, 3, p=0.0)

    def test_approximate_ppr_respects_its_error_bound(self) -> None:
        cases = [two_cliques(6), gen.karate_club_graph(weighted=True), gen.petersen_graph()]
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c", "lone"])
        g.add_edges([("a", "b", 2), ("b", "c", 1), ("c", "c", 3)])
        cases.append(g.commit("loops"))
        for s in cases:
            nodes = sorted(s.nodes())
            seeds = nodes[:2]
            for weighted in (False, True):
                volume = sum(
                    sum((2 if u == v else 1) * (w if weighted else 1) for u, w in s.neighbors(v)) for v in nodes
                )
                exact = lazy_ppr(s, seeds, 0.15, weighted)
                for eps in (1e-2, 1e-4, 1e-7):
                    got = alg.approximate_personalized_pagerank(s, seeds, alpha=0.15, epsilon=eps, weighted=weighted)
                    gap = 0.0
                    for v in nodes:
                        p = got.get(v, 0.0)
                        self.assertLessEqual(p, exact[v] + 1e-12, (v, eps))
                        gap += exact[v] - p
                    self.assertLessEqual(gap, eps * volume + 1e-12)
        lonely = cg.from_edges([], nodes=["x", "y"], directed=False)
        self.assertEqual(alg.approximate_personalized_pagerank(lonely, "x"), {"x": 1.0})
        with self.assertRaises(cg.InvalidValueError):
            alg.approximate_personalized_pagerank(two_cliques(3), [], epsilon=1e-3)
        with self.assertRaises(cg.InvalidValueError):
            alg.approximate_personalized_pagerank(two_cliques(3), "a0", alpha=0.0)

    def test_single_loop_push_rounding(self) -> None:
        s = cg.from_edges([("a", "a")], directed=False)
        for epsilon in (1e-6, 1e-25, 5e-324):
            score = alg.approximate_personalized_pagerank(s, "a", alpha=0.18, epsilon=epsilon)["a"]
            self.assertLessEqual(score, 1.0)
            self.assertAlmostEqual(score, 1.0, delta=2 * epsilon + 1e-14)

    def test_approximate_ppr_refuses_endless_work(self) -> None:
        # The bound 1 / (alpha * epsilon) overflowed to infinity, and the calls never returned.
        pair = cg.from_edges([("a", "b", 1)], directed=False)
        for alpha, epsilon in ((1e-12, 1e-305), (1e-16, 1e-2), (1e-300, 1e-300)):
            wanted = cg.InvalidValueError if 1 - alpha == 1 else cg.LimitExceededError
            for push in (alg.approximate_personalized_pagerank, alg.pagerank_nibble):
                with self.assertRaises(wanted):
                    push(pair, "a", alpha=alpha, epsilon=epsilon)
        # The size of 1 / (alpha * epsilon) alone is no reason to refuse: a small graph needs
        # few pushes.
        rng = random.Random(454)
        for case in range(30):
            s = gen.gnp_random_graph(rng.randint(2, 12), 0.5, seed=case)
            node = rng.choice(s.nodes())
            alpha = rng.choice([0.01, 0.2, 0.9, 1.0])
            got = alg.approximate_personalized_pagerank(s, node, alpha=alpha, epsilon=10.0 ** -rng.randint(12, 300))
            exact = lazy_ppr(s, [node], alpha, False)
            for v in s.nodes():
                self.assertAlmostEqual(got.get(v, 0.0), exact[v], places=9)
        # The smallest float is an epsilon like any other: residuals as small once circulated for
        # as many pushes as the weights allowed.
        for weight in (1, 1000, 10**18):
            chain = cg.from_edges([("a", "b", 1), ("b", "c", weight)], directed=False)
            for alpha in (0.15, 0.01):
                got = alg.approximate_personalized_pagerank(chain, "a", alpha=alpha, epsilon=5e-324, weighted=True)
                exact = lazy_ppr(chain, ["a"], alpha, True)
                for v in chain.nodes():
                    self.assertAlmostEqual(got[v], exact[v], places=9)

    def test_sweep_cut_is_the_best_prefix(self) -> None:
        rng = random.Random(2)
        for seed in range(6):
            s = gen.gnp_random_graph(16, 0.3, seed=seed)
            scores = {v: rng.random() for v in s.nodes() if rng.random() < 0.8}
            phi, cluster = alg.sweep_cut(s, scores)
            order = sorted((v for v in scores if scores[v] > 0), key=lambda v: (-scores[v], v))
            best = math.inf
            best_set: list[str] = []
            for i in range(1, len(order) + 1):
                prefix = order[:i]
                rest = [v for v in s.nodes() if v not in prefix]
                if not rest:
                    continue
                try:
                    value = alg.conductance(s, prefix)
                except cg.ChronographError:
                    continue
                if not math.isnan(value) and value < best - 1e-12:
                    best, best_set = value, sorted(prefix)
            self.assertAlmostEqual(phi, best, places=12)
            self.assertEqual(cluster, best_set)

    def test_pagerank_nibble_finds_the_seed_community(self) -> None:
        s = two_cliques(6)
        phi, cluster = alg.pagerank_nibble(s, "a2", alpha=0.1, epsilon=1e-6)
        self.assertEqual(cluster, [f"a{i}" for i in range(6)])
        self.assertAlmostEqual(phi, 1 / 31)
        with self.assertRaises(cg.GraphKindError):
            alg.pagerank_nibble(gen.path_graph(3, directed=True), "0")


if __name__ == "__main__":
    unittest.main()
