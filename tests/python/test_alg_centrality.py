"""Algorithm library: centrality measures, checked against NetworkX (pure-Python code paths) and
against brute force."""

from __future__ import annotations

import itertools
import json
import math
import os
import pickle
import subprocess
import sys
import unittest
from typing import Any

import chronograph as cg
from _oracle import OracleCase, connected_pair, needs_networkx, nx, nx_weight, random_pair
from chronograph import algorithms as alg

SEEDS = range(5)


def laplacian_energy(g: Any, removed: str | None, weighted: bool) -> float:
    """Sum of squared Laplacian entries (= sum of squared eigenvalues) after removing a node and
    adjusting the diagonal as NetworkX does (brute force)."""
    nodes = [v for v in g if v != removed]

    def w(u: str, v: str) -> float:
        return float(g[u][v]["weight"]) if weighted else 1.0

    total = 0.0
    for u in nodes:
        degree = sum(w(u, v) for v in g[u] if v != u)
        if removed is not None and g.has_edge(u, removed):
            degree -= w(u, removed)
        total += degree * degree
        total += sum(w(u, v) ** 2 for v in g[u] if v != u and v != removed)
    return total


@needs_networkx
class Centrality(OracleCase):
    def test_raw_katz_with_large_constant(self) -> None:
        for v, alpha, score in (("a", 0.0, 1e308), ("b", 0.1, 1.2e308)):
            s = cg.from_edges([("a", v, 2)], directed=True)
            x = alg.katz_centrality(s, alpha=alpha, beta=1e308, weighted=True, normalized=False, max_iter=3)
            self.assertEqual(x["a"], 1e308)
            self.assertTrue(math.isclose(x[v], score, rel_tol=1e-15))

    def test_degree(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 20, 40, directed=directed, loops=True)
            self.assertClose(alg.degree_centrality(s), nx.degree_centrality(g))
            if directed:
                self.assertClose(alg.in_degree_centrality(s), nx.in_degree_centrality(g))
                self.assertClose(alg.out_degree_centrality(s), nx.out_degree_centrality(g))
        u, _ = random_pair(0, 4, 3, directed=False)
        with self.assertRaises(cg.GraphKindError):
            alg.in_degree_centrality(u)
        self.assertEqual(alg.degree_centrality(cg.from_edges([], nodes=["a"])), {"a": 1.0})

    def test_closeness_and_harmonic(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = random_pair(seed, 25, 40, directed=directed)
            w = nx_weight(weighted)
            for wf in (False, True):
                self.assertClose(
                    alg.closeness_centrality(s, weighted=weighted, wf_improved=wf),
                    nx.closeness_centrality(g, distance=w, wf_improved=wf),
                )
            self.assertClose(alg.harmonic_centrality(s, weighted=weighted), nx.harmonic_centrality(g, distance=w))

    def test_betweenness(self) -> None:
        for seed, directed, weighted in itertools.product(SEEDS, (False, True), (False, True)):
            s, g = random_pair(seed, 24, 50, directed=directed, wmax=4, loops=True)
            w = nx_weight(weighted)
            for normalized, endpoints in itertools.product((False, True), (False, True)):
                with self.subTest(seed=seed, directed=directed, weighted=weighted, n=normalized, e=endpoints):
                    want = nx.betweenness_centrality(g, normalized=normalized, weight=w, endpoints=endpoints)
                    got = alg.betweenness_centrality(s, weighted=weighted, normalized=normalized, endpoints=endpoints)
                    self.assertClose(got, want)
                    full = alg.betweenness_centrality(
                        s, weighted=weighted, normalized=normalized, endpoints=endpoints, k=len(g), seed=seed
                    )
                    self.assertClose(full, want)
            self.assertClose(
                alg.edge_betweenness_centrality(s, weighted=weighted),
                {
                    (min(a, b), max(a, b)) if not directed else (a, b): x
                    for (a, b), x in nx.edge_betweenness_centrality(g, weight=w).items()
                },
            )
            self.assertClose(
                alg.edge_betweenness_centrality(s, weighted=weighted, normalized=False),
                {
                    (min(a, b), max(a, b)) if not directed else (a, b): x
                    for (a, b), x in nx.edge_betweenness_centrality(g, weight=w, normalized=False).items()
                },
            )
            sources, targets = ["n00", "n03", "n07", "n11"], ["n01", "n03", "n19", "n22"]
            for normalized in (False, True):
                self.assertClose(
                    alg.betweenness_centrality_subset(s, sources, targets, weighted=weighted, normalized=normalized),
                    nx.betweenness_centrality_subset(g, sources, targets, normalized=normalized, weight=w),
                )

    def test_zero_cost_cycles_through_the_source_are_none(self) -> None:
        arcs = [("s", "a", 0), ("s", "b", 0), ("b", "a", 0)]

        def between(edges: list[tuple[str, str, int]]) -> dict[str, float]:
            g = cg.Graph(directed=True)
            g.add_nodes(["s", "a", "b"])
            g.add_edges(edges)
            return alg.betweenness_centrality_subset(g.commit(), ["s"], ["a"])

        # Every simple path costs 0. The arc back into the source is on none of them.
        for edges in (arcs, [*arcs, ("a", "s", 0)]):
            paths = list(nx.all_simple_paths(nx.DiGraph([(u, v) for u, v, _ in edges]), "s", "a"))
            self.assertEqual(sorted(paths), [["s", "a"], ["s", "b", "a"]])
            self.assertEqual(between(edges), {"a": 0.0, "b": sum("b" in p for p in paths) / len(paths), "s": 0.0})
        # A cycle beside the source: b -> a does not count, for a settles before b.
        self.assertEqual(between([*arcs, ("a", "b", 0)]), {"a": 0.0, "b": 0.0, "s": 0.0})

    def test_parallel_searches_match_networkx_and_any_thread_count(self) -> None:
        # n * (n + adjacency entries) exceeds 2**16, so these run on several threads.
        s, g = random_pair(11, 300, 900, directed=False)
        between, close = alg.betweenness_centrality(s), alg.closeness_centrality(s)
        self.assertClose(between, nx.betweenness_centrality(g, weight="weight"))
        self.assertClose(close, nx.closeness_centrality(g, distance="weight"))
        script = (
            "import json, pickle, sys\n"
            "from chronograph import algorithms as alg\n"
            "s = pickle.loads(sys.stdin.buffer.read())\n"
            "print(json.dumps([alg.betweenness_centrality(s), alg.closeness_centrality(s)]))\n"
        )
        for threads in ("1", "3", "0", "many"):  # "0" and "many" are ignored (default)
            run = subprocess.run(
                [sys.executable, "-I", "-c", script],
                input=pickle.dumps(s),
                capture_output=True,
                env={**os.environ, "CHRONOGRAPH_NUM_THREADS": threads},
                check=True,
            )
            self.assertEqual(json.loads(run.stdout), [between, close], threads)

    def test_sampled_betweenness(self) -> None:
        s, _ = random_pair(7, 40, 90, directed=False)
        a = alg.betweenness_centrality(s, k=10, seed=1)
        self.assertEqual(a, alg.betweenness_centrality(s, k=10, seed=1))
        self.assertNotEqual(a, alg.betweenness_centrality(s, k=10, seed=2))
        exact = alg.betweenness_centrality(s)
        self.assertEqual(set(a), set(exact))
        one = alg.betweenness_centrality(s, k=1, seed=3)
        self.assertEqual(sum(math.isnan(x) for x in one.values()), 1)
        for bad in (0, 41):
            with self.assertRaises(cg.InvalidValueError):
                alg.betweenness_centrality(s, k=bad)

    def test_spectral_iterations(self) -> None:
        for seed, weighted in itertools.product(SEEDS, (False, True)):
            s, g = connected_pair(seed, 20, 25, directed=False)
            w = nx_weight(weighted)
            self.assertClose(
                alg.eigenvector_centrality(s, weighted=weighted, tol=1e-10, max_iter=10_000),
                nx.eigenvector_centrality(g, weight=w, tol=1e-10, max_iter=10_000),
                tol=1e-6,
            )
            self.assertClose(
                alg.katz_centrality(s, alpha=0.02, weighted=weighted),
                nx.katz_centrality(g, alpha=0.02, weight=w),
                tol=1e-6,
            )
            self.assertClose(
                alg.katz_centrality(s, alpha=0.02, beta=2.0, weighted=weighted, normalized=False),
                nx.katz_centrality(g, alpha=0.02, beta=2.0, weight=w, normalized=False),
                tol=1e-6,
            )
            d, dg = connected_pair(seed, 18, 30, directed=True)
            self.assertClose(
                alg.eigenvector_centrality(d, tol=1e-10, max_iter=10_000),
                nx.eigenvector_centrality(dg, tol=1e-10, max_iter=10_000),
                tol=1e-6,
            )
            hubs, auths = alg.hits(d, weighted=weighted, tol=1e-12, max_iter=10_000)
            from networkx.algorithms.link_analysis.hits_alg import _hits_python

            plain = dg if weighted else nx.DiGraph(dg.edges())
            plain.add_nodes_from(dg)
            want_h, want_a = _hits_python(plain, tol=1e-12, max_iter=10_000)
            self.assertClose(hubs, want_h, tol=1e-6)
            self.assertClose(auths, want_a, tol=1e-6)
        with self.assertRaises(cg.ConvergenceError) as ctx:
            alg.eigenvector_centrality(s, max_iter=1)
        self.assertEqual(ctx.exception.iterations, 1)
        self.assertIsInstance(ctx.exception, RuntimeError)
        with self.assertRaises(cg.ConvergenceError):
            alg.katz_centrality(s, alpha=1.0, max_iter=50)
        with self.assertRaises(cg.InvalidValueError):
            alg.eigenvector_centrality(cg.Graph().commit())
        with self.assertRaises(cg.InvalidValueError):
            alg.eigenvector_centrality(s, tol=0.0)
        self.assertEqual(alg.katz_centrality(cg.Graph().commit()), {})
        lonely = cg.from_edges([], nodes=["a", "b"])
        self.assertEqual(alg.hits(lonely), ({"a": 0.5, "b": 0.5}, {"a": 0.5, "b": 0.5}))

    def test_normalized_katz_does_not_depend_on_the_size_of_beta(self) -> None:
        # The absolute tolerance once accepted the first, uniform iterate of a small beta.
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = connected_pair(seed, 15, 20, directed=directed)
            want = nx.katz_centrality(g, alpha=0.1, tol=1e-13, max_iter=10_000)
            for beta in (1.0, 1e-6, 1e-9, 1e-300, 1e300, -1e-9):
                got = alg.katz_centrality(s, alpha=0.1, beta=beta, tol=1e-13)
                self.assertClose(got, {v: math.copysign(x, beta) for v, x in want.items()}, tol=1e-10)

    def test_hits_without_strengths_are_uniform(self) -> None:
        even = {"a": 1 / 3, "b": 1 / 3, "c": 1 / 3}
        for directed in (False, True):
            s = cg.from_edges([("a", "b", 0), ("a", "c", 0)], directed=directed)
            for normalized in (False, True):
                self.assertEqual(alg.hits(s, weighted=True, normalized=normalized), (even, even))
        # Unweighted, both arcs count.
        self.assertEqual(alg.hits(s), ({"a": 1.0, "b": 0.0, "c": 0.0}, {"a": 0.0, "b": 0.5, "c": 0.5}))

    def test_laplacian(self) -> None:
        for seed, weighted in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 15, 25, directed=False, loops=True)
            full = laplacian_energy(g, None, weighted)
            want = {v: (full - laplacian_energy(g, v, weighted)) / full for v in g}
            self.assertClose(alg.laplacian_centrality(s, weighted=weighted), want)
            raw = {v: full - laplacian_energy(g, v, weighted) for v in g}
            self.assertClose(alg.laplacian_centrality(s, weighted=weighted, normalized=False), raw)
        with self.assertRaises(cg.InvalidValueError):
            alg.laplacian_centrality(cg.from_edges([], nodes=["a"], directed=False))
        self.assertEqual(
            alg.laplacian_centrality(cg.from_edges([], nodes=["a"], directed=False), normalized=False), {"a": 0.0}
        )

    def test_voterank(self) -> None:
        for seed, directed in itertools.product(SEEDS, (False, True)):
            s, g = random_pair(seed, 30, 60, directed=directed, loops=True)
            self.assertEqual(alg.voterank(s), nx.voterank(g))
            self.assertEqual(alg.voterank(s, 5), nx.voterank(g, 5))
        self.assertEqual(alg.voterank(cg.Graph().commit()), [])


if __name__ == "__main__":
    unittest.main()
