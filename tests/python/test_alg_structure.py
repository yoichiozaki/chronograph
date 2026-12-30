"""Algorithm library: clustering, link prediction, statistics, DAGs, cycles, Euler and simple
paths, and trees, checked against NetworkX (pure-Python code paths) and brute force."""

from __future__ import annotations

import itertools
import math
import random
import statistics
import sys
import unittest
from collections.abc import Callable
from fractions import Fraction
from typing import Any, ClassVar

import chronograph as cg
from _oracle import OracleCase, build, connected_pair, names, needs_networkx, nx, nx_weight, random_pair
from chronograph import algorithms as alg

SEEDS = range(5)


def integer_determinant(m: list[list[int]]) -> int:
    """Bareiss's elimination, whose divisions have no remainder."""
    n, sign, last = len(m), 1, 1
    for p in range(n - 1):
        if m[p][p] == 0:
            swap = next((i for i in range(p + 1, n) if m[i][p]), None)
            if swap is None:
                return 0
            m[p], m[swap], sign = m[swap], m[p], -sign
        for i in range(p + 1, n):
            for j in range(p + 1, n):
                m[i][j] = (m[i][j] * m[p][p] - m[i][p] * m[p][j]) // last
        last = m[p][p]
    return sign * m[-1][-1]


def random_dag(seed: int, n: int, m: int) -> tuple[cg.Snapshot, Any]:
    rng = random.Random(seed)
    nodes = names(n)
    order = nodes[:]
    rng.shuffle(order)
    rank = {v: i for i, v in enumerate(order)}
    edges: set[tuple[str, str]] = set()
    while len(edges) < m:
        u, v = rng.sample(nodes, 2)
        if rank[u] > rank[v]:
            u, v = v, u
        edges.add((u, v))
    # Sorted, so that weights do not depend on the per-process string hash order.
    return build(True, nodes, [(u, v, rng.randint(1, 9)) for u, v in sorted(edges)])


def exact_correlation(xs: list[Fraction], ys: list[Fraction]) -> float:
    """The Pearson correlation from exact moments, NaN without variance."""

    def moment(a: list[Fraction], b: list[Fraction]) -> Fraction:
        return len(a) * sum((x * y for x, y in zip(a, b, strict=True)), Fraction(0)) - sum(a) * sum(b)

    covariance, variances = moment(xs, ys), moment(xs, xs) * moment(ys, ys)
    if not variances:
        return math.nan
    size = math.sqrt(covariance**2 / variances)
    return size if covariance > 0 else -size


@needs_networkx
class Clustering(OracleCase):
    def test_unweighted(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 25, 70, directed=directed, loops=True)
            self.assertClose(alg.clustering(s), nx.clustering(g))
            self.assertAlmostEqual(alg.average_clustering(s), nx.average_clustering(g), places=12)
            self.assertAlmostEqual(
                alg.average_clustering(s, count_zeros=False), nx.average_clustering(g, count_zeros=False), places=12
            )
            if not directed:
                self.assertEqual(alg.triangles(s), nx.triangles(g))
                self.assertAlmostEqual(alg.transitivity(s), nx.transitivity(g), places=12)
                self.assertClose(alg.square_clustering(s), nx.square_clustering(g))
                self.assertEqual(alg.generalized_degree(s), {v: dict(c) for v, c in nx.generalized_degree(g).items()})
                self.assertClose(alg.average_neighbor_degree(s), nx.average_neighbor_degree(g))
                self.assertClose(alg.average_degree_connectivity(s), nx.average_degree_connectivity(g))
                self.assertClose(
                    alg.average_neighbor_degree(s, weighted=True), nx.average_neighbor_degree(g, weight="weight")
                )
                self.assertClose(
                    alg.average_degree_connectivity(s, weighted=True),
                    nx.average_degree_connectivity(g, weight="weight"),
                )
            else:
                for src, tgt in itertools.product(("in", "out", "in+out"), repeat=2):
                    self.assertClose(
                        alg.average_neighbor_degree(s, source=src, target=tgt),  # type: ignore[arg-type]
                        nx.average_neighbor_degree(g, source=src, target=tgt),
                    )
                    self.assertClose(
                        alg.average_degree_connectivity(s, source=src, target=tgt, weighted=True),  # type: ignore[arg-type]
                        nx.average_degree_connectivity(g, source=src, target=tgt, weight="weight"),
                    )

    def test_weighted_against_brute_force(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 18, 50, directed=False, loops=True)
            top = max(d["weight"] for _, _, d in g.edges(data=True))
            want = {}
            for v in g:
                nbrs = [u for u in g[v] if u != v]
                tri = sum(
                    (g[v][a]["weight"] * g[a][b]["weight"] * g[b][v]["weight"] / top**3) ** (1 / 3)
                    for a, b in itertools.combinations(nbrs, 2)
                    if g.has_edge(a, b)
                )
                d = len(nbrs)
                want[v] = 0.0 if tri == 0 else 2 * tri / (d * (d - 1))
            self.assertClose(alg.clustering(s, weighted=True), want)

    def test_rich_club(self) -> None:
        for seed in SEEDS:
            s, g = random_pair(seed, 30, 80, directed=False)
            self.assertClose(alg.rich_club_coefficient(s), nx.rich_club_coefficient(g, normalized=False))
        with self.assertRaises(cg.InvalidValueError):
            alg.rich_club_coefficient(cg.from_edges([("a", "a")], directed=False))


@needs_networkx
class LinkPrediction(OracleCase):
    def test_pair_scores(self) -> None:
        def as_dict(rows: Any) -> dict[frozenset[str], float]:
            return {frozenset((u, v)): p for u, v, p in rows}

        for seed in SEEDS:
            s, g = random_pair(seed, 18, 40, directed=False, loops=True)
            pairs = [("n00", "n01"), ("n02", "n09"), ("n05", "n13")]
            for ours, theirs in (
                (alg.jaccard_coefficient, nx.jaccard_coefficient),
                (alg.adamic_adar_index, nx.adamic_adar_index),
                (alg.resource_allocation_index, nx.resource_allocation_index),
                (alg.preferential_attachment, nx.preferential_attachment),
            ):
                self.assertClose(as_dict(ours(s)), as_dict(theirs(g)))
                self.assertClose(as_dict(ours(s, pairs)), as_dict(theirs(g, pairs)))
            self.assertClose(
                as_dict(alg.common_neighbor_centrality(s, pairs)), as_dict(nx.common_neighbor_centrality(g, pairs))
            )
            self.assertEqual(alg.common_neighbors(s, "n00", "n03"), sorted(nx.common_neighbors(g, "n00", "n03")))

    def test_simrank_against_definition(self) -> None:
        for seed, directed in itertools.product(range(3), (False, True)):
            s, g = random_pair(seed, 10, 20, directed=directed)
            got = alg.simrank_similarity(s, tolerance=1e-10, max_iterations=10_000)
            sim = {u: {v: float(u == v) for v in g} for u in g}
            preds = g.pred if directed else g.adj
            for _ in range(10_000):
                new = {
                    u: {
                        v: 1.0
                        if u == v
                        else (
                            0.9 * sum(sim[a][b] for a in preds[u] for b in preds[v]) / (len(preds[u]) * len(preds[v]))
                            if preds[u] and preds[v]
                            else 0.0
                        )
                        for v in g
                    }
                    for u in g
                }
                done = all(abs(new[u][v] - sim[u][v]) < 1e-12 for u in g for v in g)
                sim = new
                if done:
                    break
            for u in g:
                self.assertClose(got[u], sim[u], tol=1e-8)
            self.assertAlmostEqual(
                alg.simrank_similarity(s, "n00", "n01", tolerance=1e-10), got["n00"]["n01"], places=8
            )
            self.assertEqual(set(alg.simrank_similarity(s, "n00")), set(g))
            # A target alone gives its column of the full matrix (typed by the stub overloads).
            column = {u: got[u]["n01"] for u in g}
            by_keyword: dict[str, float] = alg.simrank_similarity(
                s, target="n01", tolerance=1e-10, max_iterations=10_000
            )
            positional: dict[str, float] = alg.simrank_similarity(
                s, None, "n01", tolerance=1e-10, max_iterations=10_000
            )
            self.assertEqual(by_keyword, column)
            self.assertEqual(positional, column)


@needs_networkx
class Statistics(OracleCase):
    def test_basic(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 20, 45, directed=directed, loops=True)
            self.assertAlmostEqual(alg.density(s), nx.density(g), places=12)
            self.assertEqual(alg.degree_histogram(s), nx.degree_histogram(g))
            self.assertEqual(alg.is_regular(s), nx.is_regular(g))
            self.assertEqual(alg.number_of_selfloops(s), nx.number_of_selfloops(g))
            self.assertEqual(alg.nodes_with_selfloops(s), sorted(nx.nodes_with_selfloops(g)))
            want_non = sorted(nx.non_edges(g)) if directed else sorted(tuple(sorted(e)) for e in nx.non_edges(g))
            self.assertEqual(sorted(alg.non_edges(s)), [tuple(e) for e in want_non])
            if directed:
                self.assertAlmostEqual(alg.reciprocity(s), nx.reciprocity(g), places=12)
                self.assertAlmostEqual(alg.overall_reciprocity(s), nx.overall_reciprocity(g), places=12)
                self.assertEqual(alg.reciprocity(s, list(g)), nx.reciprocity(g, list(g)))
                self.assertEqual(alg.reciprocity(s, "n00"), nx.reciprocity(g, "n00"))
        ring = cg.from_edges([("a", "b"), ("b", "c"), ("c", "a")], directed=False)
        self.assertTrue(alg.is_k_regular(ring, 2))
        self.assertTrue(alg.is_complete(ring))
        self.assertFalse(alg.is_empty(ring))

    def test_assortativity(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 25, 60, directed=directed, loops=True)
            arcs = list(g.edges()) if directed else [(u, v) for u in g for v in g[u]]
            for x, y in [("out", "in"), ("in", "out"), ("out", "out"), ("in", "in")] if directed else [("out", "in")]:
                if directed:
                    xd = g.out_degree if x == "out" else g.in_degree
                    yd = g.out_degree if y == "out" else g.in_degree
                else:
                    xd = yd = g.degree
                want = statistics.correlation([xd(u) for u, _ in arcs], [yd(v) for _, v in arcs])
                self.assertAlmostEqual(alg.degree_assortativity_coefficient(s, x=x, y=y), want, places=9)  # type: ignore[arg-type]
            values = {v: float(i % 7) for i, v in enumerate(g)}
            want = statistics.correlation([values[u] for u, _ in arcs], [values[v] for _, v in arcs])
            self.assertAlmostEqual(alg.numeric_assortativity_coefficient(s, values), want, places=9)
            labels = {v: ("red", "green", "blue")[i % 3] for i, v in enumerate(g)}
            cats = sorted(set(labels.values()))
            e = {(a, b): 0.0 for a in cats for b in cats}
            for u, v in arcs:
                e[labels[u], labels[v]] += 1 / len(arcs)
            ab = sum(sum(e[a, b] for b in cats) * sum(e[b, a] for b in cats) for a in cats)
            want = (sum(e[a, a] for a in cats) - ab) / (1 - ab)
            self.assertAlmostEqual(alg.attribute_assortativity_coefficient(s, labels), want, places=9)
        self.assertTrue(math.isnan(alg.degree_assortativity_coefficient(cg.from_edges([], nodes=["a"]))))

    def test_assortativity_refuses_unknown_nodes_and_skips_nodes_without_a_value(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c"), ("c", "d")], directed=False)
        part = alg.subgraph(s, ["a", "b", "c"])
        calls: list[tuple[Callable[..., float], dict[str, Any]]] = [
            (alg.numeric_assortativity_coefficient, {"a": 1, "b": 2, "c": 4}),
            (alg.numeric_assortativity_coefficient, {"a": 1.5, "b": 2, "c": 4}),
            (alg.attribute_assortativity_coefficient, {"a": "x", "b": "y", "c": "y"}),
        ]
        for function, values in calls:
            with self.subTest(function.__name__, values=values):
                self.assertEqual(function(s, values), function(part, values))
                with self.assertRaisesRegex(cg.NodeNotFoundError, "'missing'"):
                    function(s, {**values, "missing": values["a"]})

    def test_assortativity_of_nearly_equal_numbers(self) -> None:
        # Strengths above 2**53 and values with a common offset were once rounded to the same float.
        rng = random.Random(309)
        for case in range(200):
            directed = case % 2 == 0
            nodes = names(rng.randint(2, 6))
            pairs = itertools.product(nodes, nodes) if directed else itertools.combinations_with_replacement(nodes, 2)
            edges = [(u, v, 2**64 - 1 - rng.randrange(4)) for u, v in pairs if rng.random() < 0.5]
            s = cg.from_edges(edges, nodes=nodes, directed=directed)
            arcs = [(u, v) for u, v, _ in edges]
            if not directed:
                arcs += [(v, u) for u, v, _ in edges if u != v]
            out = {n: Fraction(sum(w for u, _, w in edges if u == n)) for n in nodes}
            into = {n: Fraction(sum(w for _, v, w in edges if v == n)) for n in nodes}
            if not directed:
                out = into = {n: out[n] + into[n] for n in nodes}
            offset = rng.choice([0.0, 1.0, -3e15, 2.0**60, 1e300])
            values = {n: offset + rng.randrange(5) * math.ulp(offset) for n in nodes}
            exact = {n: Fraction(x) for n, x in values.items()}
            for got, xs, ys in (
                (alg.degree_assortativity_coefficient(s, weighted=True), out, into),
                (alg.numeric_assortativity_coefficient(s, values), exact, exact),
            ):
                want = exact_correlation([xs[u] for u, _ in arcs], [ys[v] for _, v in arcs])
                if math.isnan(want):
                    self.assertTrue(math.isnan(got), case)
                else:
                    self.assertAlmostEqual(got, want, places=12)
        edge = cg.from_edges([("a", "b")], directed=False)
        self.assertEqual(alg.numeric_assortativity_coefficient(edge, {"a": 1.0, "b": math.nextafter(1.0, 2.0)}), -1.0)

    def test_assortativity_of_adjacent_measurements(self) -> None:
        s = cg.from_edges([("a", "b")], directed=False)
        for a, b in ((2**53, 2**53 + 1), (float(2**53), math.nextafter(float(2**53), math.inf))):
            self.assertEqual(alg.numeric_assortativity_coefficient(s, {"a": a, "b": b}), -1.0)


@needs_networkx
class Dags(OracleCase):
    def test_orders_and_paths(self) -> None:
        for seed in SEEDS:
            s, g = random_dag(seed, 14, 25)
            self.assertTrue(alg.is_directed_acyclic_graph(s))
            self.assertEqual(alg.topological_generations(s), [sorted(x) for x in nx.topological_generations(g)])
            self.assertEqual(alg.lexicographical_topological_sort(s), list(nx.lexicographical_topological_sort(g)))
            for weighted in (False, True):
                w = nx_weight(weighted)
                length = alg.dag_longest_path_length(s, weighted=weighted)
                self.assertEqual(length, nx.dag_longest_path_length(g, weight=w or "none", default_weight=1))
                path = alg.dag_longest_path(s, weighted=weighted)
                self.assertEqual(sum(g[a][b]["weight"] if weighted else 1 for a, b in itertools.pairwise(path)), length)
            closure = alg.transitive_closure(s)
            self.assertEqual(sorted((u, v) for u, v, _ in closure.edges()), sorted(nx.transitive_closure(g).edges()))
            reduction = alg.transitive_reduction(s)
            self.assertEqual(
                sorted((u, v) for u, v, _ in reduction.edges()), sorted(nx.transitive_reduction(g).edges())
            )
            for u, v in (("n00", "n05"), ("n03", "n11")):
                lca = alg.lowest_common_ancestor(s, u, v)
                common = (nx.ancestors(g, u) | {u}) & (nx.ancestors(g, v) | {v})
                if lca is None:
                    self.assertEqual(common, set())
                else:
                    self.assertIn(lca, common)
                    self.assertFalse(set(g.successors(lca)) & common)
            pairs = [("n00", "n05"), ("n03", "n11"), ("n02", "n02")]
            got = alg.all_pairs_lowest_common_ancestor(s, pairs)
            self.assertEqual(set(got), {p for p in pairs if alg.lowest_common_ancestor(s, *p) is not None})
        for seed in range(20):
            small, sg = random_dag(seed, 7, seed % 12)
            orders = sorted(list(t) for t in nx.all_topological_sorts(sg))
            self.assertEqual(alg.all_topological_sorts(small), orders)
            for limit in (0, 1, 2, 50):
                self.assertEqual(alg.all_topological_sorts(small, limit=limit), orders[:limit])
        for listing in (alg.all_topological_sorts, alg.find_cliques, alg.simple_cycles):
            with self.subTest(listing=listing.__name__), self.assertRaises(TypeError):
                listing(small, 1)  # type: ignore[call-arg]
        cyc = cg.from_edges([("a", "b"), ("b", "c"), ("c", "a")])
        self.assertFalse(alg.is_directed_acyclic_graph(cyc))
        with self.assertRaises(cg.NotAcyclicError):
            alg.topological_generations(cyc)
        loop = cg.from_edges([("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")])
        self.assertEqual(
            sorted((u, v) for u, v, _ in alg.transitive_closure(loop, None).edges()),
            sorted(nx.transitive_closure(nx.DiGraph([(u, v) for u, v, _ in loop.edges()]), reflexive=None).edges()),
        )
        for reflexive in (True, False):
            want = nx.transitive_closure(nx.DiGraph([(u, v) for u, v, _ in loop.edges()]), reflexive=reflexive)
            self.assertEqual(
                sorted((u, v) for u, v, _ in alg.transitive_closure(loop, reflexive).edges()), sorted(want.edges())
            )

    def test_d_separation(self) -> None:
        checked = 0
        for seed in range(8):
            s, g = random_dag(seed, 10, 14)
            nodes = sorted(g)
            rng = random.Random(seed)
            for _ in range(12):
                x, y, *rest = rng.sample(nodes, 5)
                z = rest[: rng.randint(0, 3)]
                self.assertEqual(alg.is_d_separator(s, x, y, z), nx.is_d_separator(g, {x}, {y}, set(z)))
                sep = alg.find_minimal_d_separator(s, x, y)
                want = nx.find_minimal_d_separator(g, {x}, {y})
                self.assertEqual(sep, None if want is None else sorted(want))
                if sep is not None:
                    self.assertTrue(alg.is_minimal_d_separator(s, x, y, sep))
                    self.assertTrue(nx.is_minimal_d_separator(g, {x}, {y}, set(sep)))
                    checked += 1
                self.assertEqual(alg.is_minimal_d_separator(s, x, y, z), nx.is_minimal_d_separator(g, {x}, {y}, set(z)))
        self.assertGreater(checked, 10)
        s, _ = random_dag(0, 6, 6)
        with self.assertRaises(cg.InvalidValueError):
            alg.is_d_separator(s, "n00", "n00", [])


@needs_networkx
class Cycles(OracleCase):
    def test_simple_cycles(self) -> None:
        def canon(c: list[str], directed: bool) -> tuple[str, ...]:
            i = c.index(min(c))
            r = c[i:] + c[:i]
            if not directed and len(r) > 2 and r[1] > r[-1]:
                r = [r[0], *reversed(r[1:])]
            return tuple(r)

        # A cycle through a complete DAG's source and sink, beside a 3-cycle with a DAG tail.
        dag = [(f"d{i:02}", f"d{j:02}") for i in range(12) for j in range(i + 1, 12)]
        tail = [("a", "b"), ("b", "c"), ("c", "a"), ("c", "d00"), ("d11", "e"), ("e", "d00")]
        fixed = [(True, build(True, [], [(u, v, 1) for u, v in dag + tail]))]
        for seed, directed in itertools.product(SEEDS, (False, True)):
            fixed.append((directed, random_pair(seed, 9, 16 if directed else 13, directed=directed, loops=True)))
        for directed, (s, g) in fixed:
            want = sorted(canon(c, directed) for c in nx.simple_cycles(g))
            got = alg.simple_cycles(s)
            self.assertEqual([tuple(c) for c in got], want)
            n = g.number_of_nodes()
            for bound in (1, 2, 3, 4, n - 1, n, n + 1):
                wb = sorted(canon(c, directed) for c in nx.simple_cycles(g, length_bound=bound))
                self.assertEqual([tuple(c) for c in alg.simple_cycles(s, length_bound=bound)], wb)
            self.assertEqual(len(alg.simple_cycles(s, limit=2)), min(2, len(want)))

    def test_find_cycle_and_bases(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 12, 14, directed=directed)
            found = alg.find_cycle(s)
            try:
                nx.find_cycle(g)
                has = True
            except nx.NetworkXNoCycle:
                has = False
            self.assertEqual(found is not None, has)
            if found:
                for (a, b), (c, _) in zip(found, found[1:] + found[:1], strict=True):
                    self.assertTrue(g.has_edge(a, b))
                    self.assertEqual(b, c)
            if not directed:
                self.assertEqual(alg.cycle_basis(s), nx.cycle_basis(g))
                self.assertEqual(alg.cycle_basis(s, "n03"), nx.cycle_basis(g, "n03"))
                for weighted in (False, True):
                    got = alg.minimum_cycle_basis(s, weighted=weighted)
                    want = nx.minimum_cycle_basis(g, weight=nx_weight(weighted))

                    def cost(c: list[str], weighted: bool = weighted, g: Any = g) -> int:
                        return sum(g[a][b]["weight"] if weighted else 1 for a, b in zip(c, c[1:] + c[:1], strict=True))

                    self.assertEqual(len(got), len(want))
                    self.assertEqual(sum(cost(c) for c in got), sum(cost(c) for c in want))
                girth = nx.girth(g)
                self.assertEqual(alg.girth(s), None if girth == math.inf else girth)

    def test_euler(self) -> None:
        def valid(g: Any, walk: list[tuple[str, str]], closed: bool) -> bool:
            # Edges as ordered pairs if directed, so a walk against the arcs is rejected.
            def key(e: tuple[str, str]) -> tuple[str, ...]:
                return tuple(e) if g.is_directed() else tuple(sorted(e))

            return (
                sorted(map(key, walk)) == sorted(map(key, g.edges()))
                and all(b == c for (_, b), (c, _) in itertools.pairwise(walk))
                and (not closed or walk[0][0] == walk[-1][1])
            )

        def reverse(walk: list[tuple[str, str]]) -> list[tuple[str, str]]:
            return [(b, a) for a, b in reversed(walk)]

        cases = [
            nx.cycle_graph(6),
            nx.complete_graph(5),
            nx.path_graph(5),
            nx.DiGraph([(0, 1), (1, 2), (2, 0), (2, 3), (3, 2)]),
            nx.DiGraph([(0, 1), (1, 2), (2, 3)]),
            nx.Graph([(0, 1), (1, 2), (2, 0), (2, 3), (3, 4), (4, 2), (0, 0)]),
            nx.star_graph(3),
        ]
        for case in cases:
            g = nx.relabel_nodes(case, {v: f"v{v}" for v in case})
            s = cg.from_networkx(g)
            self.assertEqual(alg.is_eulerian(s), nx.is_eulerian(g))
            self.assertEqual(alg.is_semieulerian(s), nx.is_semieulerian(g))
            self.assertEqual(alg.has_eulerian_path(s), nx.has_eulerian_path(g))
            for v in g:
                self.assertEqual(alg.has_eulerian_path(s, v), nx.has_eulerian_path(g, v), v)
            if nx.is_eulerian(g):
                walk = alg.eulerian_circuit(s)
                self.assertTrue(valid(g, walk, closed=True))
                self.assertEqual(valid(g, reverse(walk), closed=True), not g.is_directed())
            if nx.has_eulerian_path(g):
                walk = alg.eulerian_path(s)
            else:
                with self.assertRaises(cg.InvalidValueError):
                    alg.eulerian_path(s)
                continue
            self.assertEqual(len(walk), g.number_of_edges())
            self.assertTrue(valid(g, walk, closed=False))
            self.assertEqual(valid(g, reverse(walk), closed=False), not g.is_directed())

    def test_simple_paths(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 9, 18, directed=directed)
            for cutoff in (None, 2, 4):
                self.assertEqual(
                    alg.all_simple_paths(s, "n00", "n05", cutoff=cutoff),
                    list(nx.all_simple_paths(g, "n00", "n05", cutoff)),
                )
                self.assertEqual(
                    alg.all_simple_paths(s, "n01", ["n03", "n06"], cutoff=cutoff),
                    list(nx.all_simple_paths(g, "n01", ["n03", "n06"], cutoff)),
                )
            self.assertEqual(alg.all_simple_paths(s, "n02", "n02"), list(nx.all_simple_paths(g, "n02", "n02")))
            path = next(iter(alg.all_simple_paths(s, "n00", "n05")), ["n00"])
            self.assertTrue(alg.is_simple_path(s, path))
            self.assertEqual(alg.is_simple_path(s, ["n00", "n00"]), nx.is_simple_path(g, ["n00", "n00"]))
            self.assertFalse(alg.is_simple_path(s, ["zz"]))
            self.assertFalse(alg.is_simple_path(s, []))


@needs_networkx
class Trees(OracleCase):
    def test_recognition_and_spanning(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 10, 9 + seed % 3, directed=directed)
            self.assertEqual(alg.is_tree(s), nx.is_tree(g))
            self.assertEqual(alg.is_forest(s), nx.is_forest(g))
            if directed:
                self.assertEqual(alg.is_arborescence(s), nx.is_arborescence(g))
                self.assertEqual(alg.is_branching(s), nx.is_branching(g))
        tree = nx.relabel_nodes(nx.balanced_tree(2, 3), lambda v: f"t{v:02}")
        self.assertTrue(alg.is_tree(cg.from_networkx(tree)))
        for seed in SEEDS:
            s, g = random_pair(seed, 20, 45, directed=False)
            want = sum(d["weight"] for _, _, d in nx.maximum_spanning_edges(g, data=True))
            self.assertEqual(sum(w for _, _, w in alg.maximum_spanning_forest(s)), want)

    def test_spanning_tree_counts(self) -> None:
        for n in range(1, 7):
            k = cg.from_networkx(nx.relabel_nodes(nx.complete_graph(n), str))
            self.assertEqual(alg.number_of_spanning_trees(k), float(n ** (n - 2)) if n > 1 else 1.0)
        for seed, directed in itertools.product(range(4), (False, True)):
            s, g = random_pair(seed, 6, 9, directed=directed, wmax=3)
            edges = list(g.edges(data="weight"))
            count = weight_sum = 0
            for subset in itertools.combinations(edges, len(g) - 1):
                h = nx.DiGraph() if directed else nx.Graph()
                h.add_nodes_from(g)
                h.add_weighted_edges_from(subset)
                ok = nx.is_arborescence(h) and h.in_degree("n00") == 0 if directed else nx.is_tree(h)
                if ok:
                    count += 1
                    weight_sum += math.prod(w for _, _, w in subset)
            root = "n00" if directed else None
            self.assertEqual(alg.number_of_spanning_trees(s, root=root), count)
            self.assertAlmostEqual(alg.number_of_spanning_trees(s, root=root, weighted=True), weight_sum)
        with self.assertRaises(cg.InvalidValueError):
            alg.number_of_spanning_trees(cg.from_edges([("a", "b")]))

    def test_weighted_spanning_tree_counts_do_not_depend_on_the_root(self) -> None:
        # A path has one spanning tree, whose weight product a float estimate missed by a factor
        # of 2,048 for some roots.
        s = cg.from_edges([("0", "1", 1), ("1", "2", 2**63), ("1", "3", 2**64 - 1)], directed=False)
        for root in (None, "0", "1", "2", "3"):
            self.assertEqual(alg.number_of_spanning_trees(s, root=root, weighted=True), float(2**63 * (2**64 - 1)))
        rng = random.Random(284)
        for case in range(60):
            directed = case % 2 == 0
            n = rng.randint(2, 9)
            weights = [1, 3, 2**31, 2**63 + 1, 2**64 - 1]
            pairs = itertools.permutations(range(n), 2) if directed else itertools.combinations(range(n), 2)
            edges = [(u, v, rng.choice(weights)) for u, v in pairs if rng.random() < 0.6]
            s = cg.from_edges([(str(u), str(v), w) for u, v, w in edges], nodes=map(str, range(n)), directed=directed)
            for r in range(n):
                # Kirchhoff and Tutte: the determinant of the in-degree matrix minus the
                # adjacency matrix without the root, by fraction-free elimination.
                a = [[0] * n for _ in range(n)]
                for u, v, w in edges:
                    for x, y in [(u, v)] if directed else [(u, v), (v, u)]:
                        a[y][y] += w
                        a[x][y] -= w
                rest = [i for i in range(n) if i != r]
                m = [[a[i][j] for j in rest] for i in rest]
                want = integer_determinant(m)
                if want == 0:
                    self.assertEqual(alg.number_of_spanning_trees(s, root=str(r), weighted=True), 0.0)
                elif want < 2**1023:
                    self.assertEqual(alg.number_of_spanning_trees(s, root=str(r), weighted=True), float(want))
        k = cg.from_networkx(nx.relabel_nodes(nx.complete_graph(120), str))
        self.assertEqual(alg.number_of_spanning_trees(k), float(120**118))
        k = cg.from_networkx(nx.relabel_nodes(nx.complete_graph(150), str))
        with self.assertRaises(cg.LimitExceededError):
            alg.number_of_spanning_trees(k)

    def test_tree_count_above_max_rounds_down(self) -> None:
        m = 2**64 - 1
        weights = [m - 1535] + [m] * 15
        self.assertGreater(math.prod(weights), sys.float_info.max)
        self.assertEqual(float(math.prod(weights)), sys.float_info.max)
        s = cg.from_edges([(str(i), str(i + 1), w) for i, w in enumerate(weights)], directed=False)
        with self.assertRaises(cg.LimitExceededError):
            alg.number_of_spanning_trees(s, weighted=True)

    def test_branchings(self) -> None:
        def total(edges: list[tuple[str, str, int]]) -> int:
            return sum(w for _, _, w in edges)

        for seed in range(10):
            s, g = random_pair(seed, 12, 40, directed=True)
            self.assertEqual(total(alg.maximum_branching(s)), nx.maximum_branching(g).size(weight="weight"))
            try:
                want_min = nx.minimum_spanning_arborescence(g).size(weight="weight")
                want_max = nx.maximum_spanning_arborescence(g).size(weight="weight")
            except nx.NetworkXException:
                with self.assertRaises(cg.InvalidValueError):
                    alg.minimum_spanning_arborescence(s)
                continue
            mn, mx = alg.minimum_spanning_arborescence(s), alg.maximum_spanning_arborescence(s)
            self.assertEqual((total(mn), total(mx)), (want_min, want_max))
            for edges in (mn, mx):
                h = nx.DiGraph([(u, v) for u, v, _ in edges])
                h.add_nodes_from(g)
                self.assertTrue(nx.is_arborescence(h))

    def test_branchings_with_a_root_against_all_of_them(self) -> None:
        reached = missed = 0
        for seed in range(60):
            rng = random.Random(seed)
            n = rng.randint(1, 5)
            nodes = names(n)
            top = 2**64 - 1 if seed % 5 == 0 else 6
            edges = [
                (u, v, rng.choice([0, 1, top - 1, top]))
                for u, v in itertools.product(nodes, nodes)
                if rng.random() < 0.5
            ]
            s = cg.from_edges(edges, nodes=nodes, directed=True)
            # Every choice of at most one incoming edge for each node, without a cycle.
            into = [[None, *(e for e in edges if e[1] == v and e[0] != v)] for v in nodes]
            branchings = []
            for choice in itertools.product(*into):
                chosen = [e for e in choice if e is not None]
                parent = {v: u for u, v, _ in chosen}
                roots = set()
                for v in nodes:
                    for _ in nodes:
                        v = parent.get(v, v)
                    roots.add(None if v in parent else v)
                if None not in roots:
                    branchings.append((sum(w for _, _, w in chosen), roots, chosen))
            for root in nodes:
                with self.subTest(seed=seed, root=root):
                    totals = [w for w, roots, _ in branchings if roots == {root}]
                    for function, best in (
                        (alg.minimum_spanning_arborescence, min),
                        (alg.maximum_spanning_arborescence, max),
                    ):
                        if not totals:
                            missed += 1
                            with self.assertRaises(cg.NotConnectedError):
                                function(s, root=root)
                            continue
                        reached += 1
                        got = function(s, root=root)
                        self.assertEqual(sum(w for _, _, w in got), best(totals))
                        self.assertIn(
                            (sum(w for _, _, w in got), {root}),
                            [(w, r) for w, r, c in branchings if c == sorted(got, key=lambda e: e[1])],
                        )
                    free = alg.maximum_branching(s, root=root)
                    self.assertEqual(sum(w for _, _, w in free), max(w for w, roots, _ in branchings if root in roots))
                    self.assertIn(sorted(free, key=lambda e: e[1]), [c for _, roots, c in branchings if root in roots])
            everything = [w for w, roots, _ in branchings if len(roots) == 1]
            if everything:
                self.assertEqual(sum(w for _, _, w in alg.minimum_spanning_arborescence(s)), min(everything))
        self.assertGreater(reached, 50)
        self.assertGreater(missed, 50)
        functions = (alg.minimum_spanning_arborescence, alg.maximum_spanning_arborescence, alg.maximum_branching)
        for function in functions:
            with self.assertRaises(cg.NodeNotFoundError):
                function(cg.from_edges([("a", "b")]), root="zz")
            with self.assertRaises(cg.GraphKindError):
                function(cg.from_edges([("a", "b")], directed=False), root="a")

    def test_steiner(self) -> None:
        for seed in range(6):
            s, g = connected_pair(seed, 14, 16, directed=False)
            terminals = sorted(random.Random(seed).sample(sorted(g), 4))
            # Optimum by brute force over node subsets containing the terminals.
            others = [v for v in g if v not in terminals]
            best = math.inf
            for r in range(len(others) + 1):
                for extra in itertools.combinations(others, r):
                    h = g.subgraph(terminals + list(extra))
                    if nx.is_connected(h):
                        best = min(best, nx.minimum_spanning_tree(h).size(weight="weight"))
            for method in ("mehlhorn", "kou"):
                tree = alg.steiner_tree(s, terminals, method=method)
                h = nx.Graph([(u, v) for u, v, _ in tree])
                self.assertTrue(nx.is_tree(h))
                self.assertTrue(set(terminals) <= set(h))
                cost = sum(w for _, _, w in tree)
                self.assertGreaterEqual(cost, best)
                self.assertLessEqual(cost, 2 * best)


class ReentrantMappings(unittest.TestCase):
    """Converting a mapping's values may run Python code that mutates the mapping; the
    bindings read a snapshot of its items and never panic."""

    def test_mutation_during_conversion_is_not_a_panic(self) -> None:
        s = cg.from_edges([("a", "b")], directed=False)
        d = cg.from_edges([("a", "b", 1)])
        layers: dict[int, Any] = {}

        def members() -> Any:
            layers[2] = ["b"]
            yield "a"

        layers[0] = members()
        self.assertEqual(sorted(alg.multipartite_layout(s, layers)), ["a"])

        class Mutating:
            def __init__(self, target: dict[Any, Any], value: int) -> None:
                self.target, self.value = target, value

            def __float__(self) -> float:
                self.target.clear()
                return float(self.value)

            def __index__(self) -> int:
                self.target.clear()
                return self.value

            def __hash__(self) -> int:
                self.target.clear()
                return self.value

            def __eq__(self, other: object) -> bool:
                return self is other

        values: dict[str, Any] = {"a": 1.0, "b": 2.0}
        values["a"] = Mutating(values, 1)
        self.assertEqual(alg.numeric_assortativity_coefficient(s, values), -1.0)
        labels: dict[str, Any] = {"a": 0, "b": 1}
        labels["a"] = Mutating(labels, 7)
        self.assertEqual(alg.attribute_assortativity_coefficient(s, labels), -1.0)
        coloring: dict[str, Any] = {"a": 0, "b": 1}
        coloring["a"] = Mutating(coloring, 1)
        self.assertFalse(alg.is_proper_coloring(s, coloring))

        class Shifting(int):
            """An int whose 128-bit conversion (a right shift) mutates ``target``."""

            target: ClassVar[dict[Any, Any]] = {}

            def __rshift__(self, other: int) -> int:
                self.target.clear()
                return int(self) >> other

        demand: dict[str, Any] = {"a": -1, "b": 1}
        Shifting.target = demand
        demand["a"] = Shifting(-1)
        self.assertEqual(alg.min_cost_flow(d, demand), (1, [("a", "b", 1)]))
        capacity: dict[Any, Any] = {}
        Shifting.target = capacity
        capacity[("a", "b")] = Shifting(1)
        self.assertEqual(alg.min_cost_flow(d, {"a": -1, "b": 1}, capacity), (1, [("a", "b", 1)]))


if __name__ == "__main__":
    unittest.main()
