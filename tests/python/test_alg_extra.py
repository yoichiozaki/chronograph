"""Oracle tests of communities, isomorphism, hashing, spectral measures, operators and generators.

NetworkX is the oracle wherever its implementation is pure Python. Spectral measures, whose
NetworkX versions need NumPy and SciPy, are checked against independent pure-Python linear
algebra (a cyclic Jacobi eigenvalue solver, exact rational elimination and power series) and
closed forms.
"""

from __future__ import annotations

import hashlib
import itertools
import json
import math
import random
import struct
import unittest
import warnings
from collections.abc import Callable, Iterable, Iterator
from decimal import Decimal, localcontext
from fractions import Fraction
from pathlib import Path
from types import MappingProxyType
from typing import Any

import chronograph as cg
from _cases import ONE_IN
from _oracle import OracleCase, connected_pair, groups, needs_networkx, nx, random_pair
from chronograph import algorithms as alg
from chronograph import generators as gen

PARITY = Path(__file__).resolve().parents[1] / "wasm" / "parity.json"


def nx_of(s: cg.Snapshot) -> Any:
    """A NetworkX copy of a snapshot with sorted insertion order."""
    g = nx.DiGraph() if s.directed else nx.Graph()
    g.add_nodes_from(sorted(s.nodes()))
    g.add_weighted_edges_from(sorted(s.edges()))
    return g


def edge_set(s: cg.Snapshot, *, weights: bool = False) -> set[tuple[Any, ...]]:
    out: set[tuple[Any, ...]] = set()
    for u, v, w in s.edges():
        if not s.directed and v < u:
            u, v = v, u
        out.add((u, v, w) if weights else (u, v))
    return out


def nx_edge_set(g: Any, name: Any = str, *, weights: bool = False) -> set[tuple[Any, ...]]:
    out: set[tuple[Any, ...]] = set()
    for u, v, d in g.edges(data=True):
        a, b = name(u), name(v)
        if not g.is_directed() and b < a:
            a, b = b, a
        out.add((a, b, d.get("weight", 1)) if weights else (a, b))
    return out


def jacobi_eigenvalues(a: list[list[float]]) -> list[float]:
    """Eigenvalues of a symmetric matrix by cyclic Jacobi rotations (independent of the
    Householder/QL solver under test)."""
    n = len(a)
    m = [row[:] for row in a]
    for _ in range(100):
        off = sum(m[i][j] ** 2 for i in range(n) for j in range(n) if i != j)
        if off < 1e-22:
            break
        for p in range(n):
            for q in range(p + 1, n):
                if abs(m[p][q]) < 1e-300:
                    continue
                theta = (m[q][q] - m[p][p]) / (2 * m[p][q])
                t = (1 if theta >= 0 else -1) / (abs(theta) + math.sqrt(theta * theta + 1))
                c = 1 / math.sqrt(t * t + 1)
                s = t * c
                for k in range(n):
                    mkp, mkq = m[k][p], m[k][q]
                    m[k][p], m[k][q] = c * mkp - s * mkq, s * mkp + c * mkq
                for k in range(n):
                    mpk, mqk = m[p][k], m[q][k]
                    m[p][k], m[q][k] = c * mpk - s * mqk, s * mpk + c * mqk
    return sorted(m[i][i] for i in range(n))


def dense(s: cg.Snapshot, weighted: bool) -> tuple[list[str], list[list[float]]]:
    nodes = sorted(s.nodes())
    index = {v: i for i, v in enumerate(nodes)}
    a = [[0.0] * len(nodes) for _ in nodes]
    for u, v, w in s.edges():
        x = float(w) if weighted else 1.0
        a[index[u]][index[v]] = x
        a[index[v]][index[u]] = x
    return nodes, a


def laplacian(a: list[list[float]], normalized: bool) -> list[list[float]]:
    n = len(a)
    off = [sum(a[i][j] for j in range(n) if j != i) for i in range(n)]
    lap = [[off[i] if i == j else -a[i][j] for j in range(n)] for i in range(n)]
    if normalized:
        deg = [sum(row) for row in a]
        s = [1 / math.sqrt(d) if d > 0 else 0.0 for d in deg]
        lap = [[lap[i][j] * s[i] * s[j] for j in range(n)] for i in range(n)]
    return lap


def matrix_exp(a: list[list[float]]) -> list[list[float]]:
    """exp(A) by its Taylor series (small matrices with small entries)."""
    n = len(a)
    result = [[float(i == j) for j in range(n)] for i in range(n)]
    term = [row[:] for row in result]
    for k in range(1, 80):
        term = [[sum(term[i][t] * a[t][j] for t in range(n)) / k for j in range(n)] for i in range(n)]
        for i in range(n):
            for j in range(n):
                result[i][j] += term[i][j]
    return result


def exact_resistance(s: cg.Snapshot, u: str, v: str, weighted: bool) -> Fraction:
    """Effective resistance by exact elimination: ground ``v``, inject a unit current at ``u``
    and solve the reduced Laplacian system over the rationals."""
    nodes = [x for x in sorted(s.nodes()) if x != v]
    index = {x: i for i, x in enumerate(nodes)}
    n = len(nodes)
    lap = [[Fraction(0)] * n for _ in range(n)]
    for a, b, w in s.edges():
        if a == b:
            continue
        c = Fraction(1, w) if weighted else Fraction(1)
        for x, y in ((a, b), (b, a)):
            if x in index:
                lap[index[x]][index[x]] += c
                if y in index:
                    lap[index[x]][index[y]] -= c
    rhs = [Fraction(int(x == u)) for x in nodes]
    for col in range(n):
        pivot = next(r for r in range(col, n) if lap[r][col] != 0)
        lap[col], lap[pivot] = lap[pivot], lap[col]
        rhs[col], rhs[pivot] = rhs[pivot], rhs[col]
        for r in range(n):
            if r != col and lap[r][col] != 0:
                f = lap[r][col] / lap[col][col]
                lap[r] = [x - f * y for x, y in zip(lap[r], lap[col], strict=True)]
                rhs[r] -= f * rhs[col]
    return rhs[index[u]] / lap[index[u]][index[u]]


@needs_networkx
class CommunityTests(OracleCase):
    def graphs(self) -> list[cg.Snapshot]:
        out = [
            gen.karate_club_graph(),
            gen.florentine_families_graph(),
            gen.connected_caveman_graph(5, 4),
            gen.planted_partition_graph(4, 8, 0.6, 0.05, seed=3),
        ]
        out += [random_pair(seed, 30, 70, directed=False)[0] for seed in range(4)]
        return out

    def test_modularity_and_partition_quality_match_networkx(self) -> None:
        rng = random.Random(1)
        for s in self.graphs():
            g = nx_of(s)
            nodes = sorted(s.nodes())
            for k in (1, 2, 5):
                label = {v: rng.randrange(k) for v in nodes}
                parts = [[v for v in nodes if label[v] == c] for c in range(k)]
                parts = [p for p in parts if p]
                for weighted, resolution in ((False, 1.0), (True, 1.0), (False, 0.5), (True, 2.0)):
                    got = alg.modularity(s, parts, resolution=resolution, weighted=weighted)
                    want = nx.community.modularity(
                        g, [set(p) for p in parts], weight="weight" if weighted else None, resolution=resolution
                    )
                    self.assertAlmostEqual(got, want, places=12)
                got_q = alg.partition_quality(s, parts)
                want_q = nx.community.partition_quality(g, [set(p) for p in parts])
                self.assertAlmostEqual(got_q[0], want_q[0], places=12)
                self.assertAlmostEqual(got_q[1], want_q[1], places=12)
                self.assertTrue(alg.is_partition(s, parts))
            self.assertFalse(alg.is_partition(s, [nodes[:-1]]))
            self.assertFalse(alg.is_partition(s, [nodes, nodes[:1]]))

    def test_directed_modularity_matches_networkx(self) -> None:
        for seed in range(4):
            s, g = random_pair(seed, 20, 60, directed=True)
            nodes = sorted(s.nodes())
            parts = [nodes[: len(nodes) // 3], nodes[len(nodes) // 3 :]]
            for weighted in (False, True):
                got = alg.modularity(s, parts, weighted=weighted)
                want = nx.community.modularity(g, [set(p) for p in parts], weight="weight" if weighted else None)
                self.assertAlmostEqual(got, want, places=12)

    def test_modularity_is_finite_for_every_resolution_and_weight(self) -> None:
        # Against exact rationals. The resolution once multiplied the raw degrees, which overflowed.
        rng = random.Random(307)
        for case in range(40):
            directed = case % 2 == 0
            nodes = [f"n{i}" for i in range(rng.randint(2, 7))]
            pairs = itertools.product(nodes, nodes) if directed else itertools.combinations_with_replacement(nodes, 2)
            edges = [(u, v, rng.choice([1, 2**64 - 1, rng.getrandbits(64)])) for u, v in pairs if rng.random() < 0.4]
            if not any(w for _, _, w in edges):
                continue
            s = cg.from_edges(edges, nodes=nodes, directed=directed)
            label = {v: rng.randrange(3) for v in nodes}
            parts = [part for c in range(3) if (part := [v for v in nodes if label[v] == c])]
            total = sum(w for _, _, w in edges)
            shares: list[tuple[Fraction, Fraction]] = []
            for part in parts:
                inside = sum(w for u, v, w in edges if u in part and v in part)
                out = sum(w for u, _, w in edges if u in part)
                into = sum(w for _, v, w in edges if v in part)
                expected = Fraction(out * into, total**2) if directed else Fraction(out + into, 2 * total) ** 2
                shares.append((Fraction(inside, total), expected))
            for resolution in (1.0, 1e200, 1e280, 1.7e308, -1e280):
                got = alg.modularity(s, parts, resolution=resolution, weighted=True)
                want = float(sum(a - Fraction(resolution) * b for a, b in shares))
                self.assertTrue(math.isclose(got, want, rel_tol=1e-12, abs_tol=1e-12), (case, resolution, got, want))

    def test_deterministic_community_methods_match_networkx(self) -> None:
        for s in self.graphs():
            g = nx_of(s)
            self.assertEqual(
                alg.label_propagation_communities(s), groups(nx.community.label_propagation_communities(g))
            )
            for k in (3, 4):
                self.assertEqual(alg.k_clique_communities(s, k), groups(nx.community.k_clique_communities(g, k)))
            got = alg.greedy_modularity_communities(s)
            self.assertEqual(got, groups(nx.community.greedy_modularity_communities(g, weight=None)))
            self.assertEqual(
                alg.greedy_modularity_communities(s, weighted=True),
                groups(nx.community.greedy_modularity_communities(g, weight="weight")),
            )

    def test_greedy_modularity_partitions_match_networkx(self) -> None:
        def nx_greedy(g: Any, cutoff: int = 1, best_n: int | None = None, **kw: Any) -> list[list[str]]:
            return groups(nx.community.greedy_modularity_communities(g, cutoff=cutoff, best_n=best_n, **kw))

        larger = [gen.barabasi_albert_graph(600, 3, seed=5), gen.powerlaw_cluster_graph(400, 3, 0.4, seed=2)]
        for s in [gen.karate_club_graph(), gen.florentine_families_graph(), gen.connected_caveman_graph(5, 4), *larger]:
            g = nx_of(s)
            self.assertEqual(alg.greedy_modularity_communities(s), nx_greedy(g))
            for resolution in (0.5, 1.7):
                self.assertEqual(
                    alg.greedy_modularity_communities(s, resolution=resolution), nx_greedy(g, resolution=resolution)
                )
            for cutoff, best_n in ((1, 2), (1, 7), (5, None), (4, 9)):
                with self.subTest(cutoff=cutoff, best_n=best_n):
                    self.assertEqual(
                        alg.greedy_modularity_communities(s, cutoff=cutoff, best_n=best_n),
                        nx_greedy(g, cutoff, best_n),
                    )
        for seed in range(4):
            s, g = random_pair(seed, 60, 150, directed=False)
            self.assertEqual(alg.greedy_modularity_communities(s, weighted=True), nx_greedy(g, weight="weight"))

    def test_greedy_modularity_unites_the_largest_components_for_best_n(self) -> None:
        cliques = [[f"{c}{i}" for i in range(k)] for c, k in (("a", 4), ("b", 5), ("c", 4), ("d", 3))]
        edges = [(u, v) for clique in cliques for u, v in itertools.combinations(clique, 2)]
        s = cg.from_edges(edges, directed=False, nodes=["e"])
        g = nx_of(s)
        for best_n in (2, 3, 4, 5):
            self.assertEqual(
                alg.greedy_modularity_communities(s, best_n=best_n),
                groups(nx.community.greedy_modularity_communities(g, best_n=best_n)),
            )
        self.assertEqual(alg.greedy_modularity_communities(s, best_n=1), [sorted(s.nodes())])
        invalid: list[tuple[int, int | None]] = [(0, None), (18, None), (1, 0), (1, 18), (4, 3)]
        for bad_cutoff, bad_best_n in invalid:
            with self.assertRaises(cg.InvalidValueError):
                alg.greedy_modularity_communities(s, cutoff=bad_cutoff, best_n=bad_best_n)
        lonely = cg.from_edges([], directed=False, nodes=["x", "y"])
        self.assertEqual(alg.greedy_modularity_communities(lonely, cutoff=5), [["x"], ["y"]])

    def test_girvan_newman_levels_match_networkx(self) -> None:
        for s in [gen.karate_club_graph(), gen.connected_caveman_graph(4, 4), gen.barbell_graph(5, 2)]:
            g = nx_of(s)
            want = [groups(level) for level in itertools.islice(nx.community.girvan_newman(g), 3)]
            self.assertEqual(alg.girvan_newman(s, 3), want)
        everything = alg.girvan_newman(gen.path_graph(4))
        self.assertEqual(everything[-1], [["0"], ["1"], ["2"], ["3"]])
        self.assertEqual(alg.girvan_newman(gen.empty_graph(2)), [[["0"], ["1"]]])

    def test_kernighan_lin_matches_networkx(self) -> None:
        cases = self.graphs() + [connected_pair(seed, 24, 30, directed=False)[0] for seed in range(4)]
        for s in cases:
            g = nx_of(s)
            nodes = sorted(s.nodes())
            rng = random.Random(len(nodes))
            for _ in range(3):
                order = nodes[:]
                rng.shuffle(order)
                a, b = order[: len(order) // 2], order[len(order) // 2 :]
                for weighted in (False, True):
                    got = alg.kernighan_lin_bisection(s, (a, b), weighted=weighted)
                    want = nx.community.kernighan_lin_bisection(
                        g, (set(a), set(b)), weight="weight" if weighted else None
                    )
                    self.assertEqual(sorted(map(sorted, got)), sorted(map(sorted, want)))
            first, second = alg.kernighan_lin_bisection(s, seed=4)
            self.assertEqual(sorted(first + second), nodes)
            self.assertEqual(len(first), len(nodes) // 2)

    def test_kernighan_lin_gains_are_exact_for_large_weights(self) -> None:
        # Weights around 2**54 differ by less than a float's resolution; NetworkX adds Python
        # ints exactly and so must the gains.
        h = 2**54
        s = cg.from_edges(
            [("a", "b", h + 1), ("a", "e", h), ("b", "c", 1), ("d", "e", h - 1)], nodes="abcdef", directed=False
        )
        got = alg.kernighan_lin_bisection(s, (list("abc"), list("def")), weighted=True, max_iter=1)
        self.assertEqual(got, (["a", "b", "c"], ["d", "e", "f"]))
        rng = random.Random(9)
        for _ in range(20):
            nodes = [f"v{i}" for i in range(8)]
            edges = [
                (u, v, rng.choice([1, h, h + 1, h + 2, 2**62 - 1]))
                for u, v in itertools.combinations(nodes, 2)
                if rng.random() < 0.5
            ]
            s = cg.from_edges(edges, nodes=nodes, directed=False)
            a, b = nodes[:4], nodes[4:]
            for max_iter in (1, 10):
                got = alg.kernighan_lin_bisection(s, (a, b), weighted=True, max_iter=max_iter)
                want = nx.community.kernighan_lin_bisection(
                    nx_of(s), (set(a), set(b)), weight="weight", max_iter=max_iter
                )
                self.assertEqual(sorted(map(sorted, got)), sorted(map(sorted, want)))

    def test_seeded_methods_return_valid_reproducible_partitions(self) -> None:
        for s in self.graphs():
            nodes = sorted(s.nodes())
            for method in (alg.louvain_communities, alg.asyn_lpa_communities, alg.fast_label_propagation_communities):
                for seed in (0, 7):
                    parts = method(s, seed=seed)
                    self.assertEqual(parts, method(s, seed=seed))
                    self.assertTrue(alg.is_partition(s, parts), method.__name__)
                    self.assertEqual(sorted(v for p in parts for v in p), nodes)

    def test_louvain_quality_is_competitive_with_networkx(self) -> None:
        for s in self.graphs():
            g = nx_of(s)
            for weighted in (False, True):
                w = "weight" if weighted else None
                ours = max(
                    alg.modularity(s, alg.louvain_communities(s, seed=seed, weighted=weighted), weighted=weighted)
                    for seed in range(5)
                )
                theirs = max(
                    nx.community.modularity(g, nx.community.louvain_communities(g, weight=w, seed=seed), weight=w)
                    for seed in range(5)
                )
                self.assertGreaterEqual(ours, theirs - 0.02)
            weighted_parts = alg.louvain_communities(s, weighted=True, resolution=0.7)
            self.assertTrue(alg.is_partition(s, weighted_parts))

    def test_asynchronous_label_propagation_reaches_a_consensus(self) -> None:
        for s in self.graphs():
            parts = alg.asyn_lpa_communities(s, seed=3)
            label = {v: i for i, p in enumerate(parts) for v in p}
            for v in s.nodes():
                nbrs = [u for u, _ in s.neighbors(v) if u != v]
                if not nbrs:
                    continue
                counts: dict[int, int] = {}
                for u in nbrs:
                    counts[label[u]] = counts.get(label[u], 0) + 1
                self.assertEqual(counts.get(label[v], 0), max(counts.values()), v)

    def test_one_vote_more_decides_whatever_the_number_of_votes(self) -> None:
        # Floats near 2**63 are 1,024 apart, so rounded sums of these weights would be ties.
        h = 2**62
        for seed in range(30):
            rng = random.Random(seed)
            pairs = [p for p in itertools.combinations("abcdefgh", 2) if rng.random() < 0.6]
            s = cg.from_edges([(u, v, h + rng.randrange(3)) for u, v in pairs], nodes="abcdefgh", directed=False)
            for method in (alg.asyn_lpa_communities, alg.fast_label_propagation_communities):
                parts = method(s, seed=seed, weighted=True)
                label = {v: i for i, p in enumerate(parts) for v in p}
                for v in s.nodes():
                    votes: dict[int, int] = {}
                    for u, w in s.neighbors(v):
                        votes[label[u]] = votes.get(label[u], 0) + w
                    if votes:
                        self.assertEqual(votes.get(label[v], 0), max(votes.values()), (method.__name__, seed, v))


@needs_networkx
class IsomorphismTests(OracleCase):
    def shuffled(self, s: cg.Snapshot, seed: int) -> tuple[cg.Snapshot, dict[str, str]]:
        nodes = sorted(s.nodes())
        perm = nodes[:]
        random.Random(seed).shuffle(perm)
        mapping = {a: "m" + b for a, b in zip(nodes, perm, strict=True)}
        return alg.relabel_nodes(s, mapping), mapping

    def test_is_isomorphic_matches_networkx(self) -> None:
        for seed in range(12):
            directed = seed % 2 == 1
            s, g = random_pair(seed, 12, 20, directed=directed, wmax=3, loops=seed % 3 == 0)
            t, _ = self.shuffled(s, seed)
            self.assertTrue(alg.is_isomorphic(s, t))
            self.assertTrue(alg.is_isomorphic(s, t, weighted=True))
            mapping = alg.find_isomorphism(s, t, weighted=True)
            assert mapping is not None
            self.assertEqual(sorted(mapping), sorted(s.nodes()))
            self.assertEqual(len(set(mapping.values())), s.node_count)
            for u, v, w in s.edges():
                self.assertEqual(t.weight(mapping[u], mapping[v]), w)
            # Perturb one edge: the result must agree with NetworkX's VF2.
            u, v, w = s.edges()[0]
            other = s.branch()
            other.remove_edge(u, v)
            candidates = [
                (a, b) for a in sorted(s.nodes()) for b in sorted(s.nodes()) if a != b and not s.has_edge(a, b)
            ]
            a, b = candidates[seed % len(candidates)]
            other.add_edge(a, b, w)
            o = other.commit("perturbed")
            want = nx.is_isomorphic(g, nx_of(o))
            self.assertEqual(alg.is_isomorphic(s, o), want)
            if not alg.could_be_isomorphic(s, o):
                self.assertFalse(want)
            want_w = nx.is_isomorphic(g, nx_of(o), edge_match=lambda x, y: x["weight"] == y["weight"])
            self.assertEqual(alg.is_isomorphic(s, o, weighted=True), want_w)

    def test_isomorphism_counts_match_networkx(self) -> None:
        cases = [gen.petersen_graph(), gen.cycle_graph(6), gen.hypercube_graph(3), gen.complete_bipartite_graph(2, 3)]
        cases += [gen.cycle_graph(5, directed=True), random_pair(3, 8, 12, directed=True)[0]]
        for s in cases:
            g = nx_of(s)
            t, _ = self.shuffled(s, 1)
            matcher = nx.isomorphism.DiGraphMatcher if s.directed else nx.isomorphism.GraphMatcher
            want = sum(1 for _ in matcher(g, nx_of(t)).isomorphisms_iter())
            got = alg.all_isomorphisms(s, t)
            self.assertEqual(len(got), want)
            self.assertEqual(len({tuple(sorted(m.items())) for m in got}), want)
            self.assertEqual(len(alg.all_isomorphisms(s, t, limit=2)), min(2, want))

    def test_subgraph_isomorphisms_match_networkx(self) -> None:
        hosts = [gen.petersen_graph(), gen.grid_2d_graph(3, 3), random_pair(5, 10, 22, directed=False)[0]]
        patterns = [gen.path_graph(3), gen.cycle_graph(4), gen.star_graph(3), gen.cycle_graph(5)]
        for host in hosts:
            g = nx_of(host)
            for pattern in patterns:
                p = nx_of(pattern)
                matcher = nx.isomorphism.GraphMatcher(g, p)
                induced = {tuple(sorted((b, a) for a, b in m.items())) for m in matcher.subgraph_isomorphisms_iter()}
                mono = {tuple(sorted((b, a) for a, b in m.items())) for m in matcher.subgraph_monomorphisms_iter()}
                got_induced = {tuple(sorted(m.items())) for m in alg.subgraph_isomorphisms(host, pattern)}
                got_mono = {tuple(sorted(m.items())) for m in alg.subgraph_isomorphisms(host, pattern, induced=False)}
                self.assertEqual(got_induced, induced)
                self.assertEqual(got_mono, mono)
                self.assertEqual(alg.is_subgraph_isomorphic(host, pattern), bool(induced))
                self.assertEqual(alg.is_subgraph_isomorphic(host, pattern, induced=False), bool(mono))

    def test_directed_subgraph_monomorphisms_match_networkx(self) -> None:
        host, g = random_pair(8, 9, 24, directed=True)
        for pattern in (gen.path_graph(3, directed=True), gen.cycle_graph(3, directed=True)):
            matcher = nx.isomorphism.DiGraphMatcher(g, nx_of(pattern))
            want = {tuple(sorted((b, a) for a, b in m.items())) for m in matcher.subgraph_monomorphisms_iter()}
            got = {tuple(sorted(m.items())) for m in alg.subgraph_isomorphisms(host, pattern, induced=False)}
            self.assertEqual(got, want)

    def test_isolated_nodes_and_components_match_networkx(self) -> None:
        # Several components and isolated nodes start many search levels from shared pools.
        for seed in range(8):
            directed = seed % 2 == 1
            s, g = random_pair(seed, 7, 4, directed=directed, loops=seed % 4 == 0)
            t, _ = self.shuffled(s, seed)
            matcher = nx.isomorphism.DiGraphMatcher if directed else nx.isomorphism.GraphMatcher
            want = {tuple(sorted(m.items())) for m in matcher(g, nx_of(t)).isomorphisms_iter()}
            self.assertEqual({tuple(sorted(m.items())) for m in alg.all_isomorphisms(s, t)}, want)
            mapping = alg.find_isomorphism(s, t)
            self.assertIn(tuple(sorted((mapping or {}).items())), want)
            pattern, p = random_pair(seed + 50, 4, 2, directed=directed)
            matcher_p = matcher(g, p)
            for induced, found in (
                (True, matcher_p.subgraph_isomorphisms_iter()),
                (False, matcher_p.subgraph_monomorphisms_iter()),
            ):
                want_sub = {tuple(sorted((b, a) for a, b in m.items())) for m in found}
                got = alg.subgraph_isomorphisms(s, pattern, induced=induced)
                self.assertEqual({tuple(sorted(m.items())) for m in got}, want_sub, (seed, induced))
        empty = gen.empty_graph(2000)
        self.assertEqual(alg.find_isomorphism(empty, empty), {v: v for v in empty.nodes()})


@needs_networkx
class HashingTests(OracleCase):
    def setUp(self) -> None:
        super().setUp()
        warnings.filterwarnings("ignore", message="The hashes produced", category=UserWarning)

    def test_graph_hash_matches_networkx(self) -> None:
        cases = [random_pair(seed, 10, 18, directed=seed % 2 == 1, wmax=4, loops=seed % 3 == 0) for seed in range(10)]
        cases.append((gen.karate_club_graph(weighted=True), nx_of(gen.karate_club_graph(weighted=True))))
        for s, g in cases:
            for iterations, digest in ((1, 16), (3, 16), (4, 8), (2, 64)):
                got = alg.weisfeiler_lehman_graph_hash(s, iterations=iterations, digest_size=digest)
                want = nx.weisfeiler_lehman_graph_hash(g, iterations=iterations, digest_size=digest)
                self.assertEqual(got, want)
                got = alg.weisfeiler_lehman_graph_hash(s, iterations=iterations, digest_size=digest, weighted=True)
                want = nx.weisfeiler_lehman_graph_hash(g, edge_attr="weight", iterations=iterations, digest_size=digest)
                self.assertEqual(got, want)
            labels = {v: len(v) % 3 for v in s.nodes()}
            nx.set_node_attributes(g, labels, "label")
            got = alg.weisfeiler_lehman_graph_hash(s, node_labels=labels)
            self.assertEqual(got, nx.weisfeiler_lehman_graph_hash(g, node_attr="label"))

    def test_subgraph_hashes_match_networkx(self) -> None:
        for seed in range(6):
            s, g = random_pair(seed, 9, 14, directed=seed % 2 == 1, wmax=3)
            for include in (False, True):
                for weighted in (False, True):
                    got = alg.weisfeiler_lehman_subgraph_hashes(
                        s, iterations=3, weighted=weighted, include_initial_labels=include
                    )
                    want = nx.weisfeiler_lehman_subgraph_hashes(
                        g, edge_attr="weight" if weighted else None, iterations=3, include_initial_labels=include
                    )
                    self.assertEqual(got, want)

    def test_labels_name_exactly_the_nodes(self) -> None:
        s = cg.from_edges([], nodes=["a", "b"])
        for function in (alg.weisfeiler_lehman_graph_hash, alg.weisfeiler_lehman_subgraph_hashes):
            with self.assertRaisesRegex(cg.NodeNotFoundError, "'c'"):
                function(s, node_labels={"a": 1, "b": 1, "d": 2, "c": 2})
            with self.assertRaisesRegex(cg.InvalidValueError, "has no label"):
                function(s, node_labels={"a": 1})

    def test_isomorphic_graphs_hash_equally(self) -> None:
        s = gen.random_regular_graph(3, 12, seed=2)
        t = alg.relabel_nodes(s, lambda v: f"x{v}")
        self.assertEqual(alg.weisfeiler_lehman_graph_hash(s), alg.weisfeiler_lehman_graph_hash(t))


def hitting_time_constant(n: int, edges: list[tuple[int, int, int]]) -> Fraction:
    """Kemeny's constant from the exact mean hitting times h_i = 1 + sum_k p_ik h_k of every
    target, weighted by the stationary distribution, for a walk from node 0."""
    a = [[Fraction(0)] * n for _ in range(n)]
    for i, j, w in edges:
        a[i][j] = a[j][i] = Fraction(w)
    degree = [sum(row, Fraction(0)) for row in a]
    total = Fraction(0)
    for target in range(1, n):
        others = [i for i in range(n) if i != target]
        m = {i: [(degree[i] if i == j else 0) - a[i][j] for j in range(n)] + [degree[i]] for i in others}
        for p in others:
            for i in others:
                if i != p:
                    f = m[i][p] / m[p][p]
                    m[i] = [x - f * y for x, y in zip(m[i], m[p], strict=True)]
        total += degree[target] / sum(degree) * m[0][n] / m[0][0]
    return total


class SpectralTests(unittest.TestCase):
    def cases(self) -> list[cg.Snapshot]:
        out = [gen.petersen_graph(), gen.path_graph(7), gen.star_graph(5), gen.karate_club_graph(weighted=True)]
        out += [connected_pair(seed, 9, 8, directed=False)[0] for seed in range(5)] if nx is not None else []
        rng = random.Random(4)
        for _ in range(4):
            g = cg.Graph(directed=False)
            g.add_nodes([f"v{i}" for i in range(8)])
            for i in range(8):
                for j in range(i + 1, 8):
                    if j == i + 1 or rng.random() < 0.4:
                        g.add_edge(f"v{i}", f"v{j}", rng.randint(1, 5))
            g.add_edge("v0", "v0", 2)
            out.append(g.commit("random"))
        return out

    def assertSpectrum(self, got: list[float], want: list[float]) -> None:
        self.assertEqual(len(got), len(want))
        for a, b in zip(got, want, strict=True):
            self.assertAlmostEqual(a, b, places=8)

    def test_spectra_match_an_independent_solver(self) -> None:
        for s in self.cases():
            for weighted in (False, True):
                _, a = dense(s, weighted)
                self.assertSpectrum(alg.adjacency_spectrum(s, weighted=weighted), jacobi_eigenvalues(a))
                for normalized in (False, True):
                    want = jacobi_eigenvalues(laplacian(a, normalized))
                    got = alg.laplacian_spectrum(s, weighted=weighted, normalized=normalized)
                    self.assertSpectrum(got, want)

    def test_closed_forms(self) -> None:
        n = 7
        self.assertSpectrum(alg.laplacian_spectrum(gen.complete_graph(n)), [0.0] + [float(n)] * (n - 1))
        self.assertSpectrum(
            alg.laplacian_spectrum(gen.cycle_graph(n)), sorted(2 - 2 * math.cos(2 * math.pi * k / n) for k in range(n))
        )
        self.assertSpectrum(alg.laplacian_spectrum(gen.petersen_graph()), [0.0] + [2.0] * 5 + [5.0] * 4)
        self.assertAlmostEqual(alg.algebraic_connectivity(gen.path_graph(n)), 2 - 2 * math.cos(math.pi / n))
        self.assertAlmostEqual(alg.estrada_index(gen.complete_graph(4)), math.exp(3) + 3 * math.exp(-1))
        self.assertAlmostEqual(alg.effective_graph_resistance(gen.complete_graph(5)), 4.0)
        self.assertAlmostEqual(alg.kemeny_constant(gen.complete_graph(5)), 16 / 5)
        self.assertAlmostEqual(alg.resistance_distance(gen.cycle_graph(6), "0", "2"), 2 * 4 / 6)
        self.assertEqual(alg.algebraic_connectivity(gen.empty_graph(3)), 0.0)
        self.assertEqual(alg.spectral_ordering(gen.path_graph(6)), ["0", "1", "2", "3", "4", "5"])

    def test_fiedler_vector_is_a_unit_eigenvector(self) -> None:
        for s in self.cases():
            nodes, a = dense(s, True)
            for normalized in (False, True):
                lam = alg.algebraic_connectivity(s, weighted=True, normalized=normalized)
                vec = alg.fiedler_vector(s, weighted=True, normalized=normalized)
                x = [vec[v] for v in nodes]
                lap = laplacian(a, normalized)
                self.assertAlmostEqual(sum(t * t for t in x), 1.0, places=9)
                for i in range(len(nodes)):
                    self.assertAlmostEqual(sum(lap[i][j] * x[j] for j in range(len(nodes))), lam * x[i], places=7)
                first = next(t for t in x if abs(t) > 1e-9)
                self.assertGreater(first, 0)
            order = alg.spectral_ordering(s, weighted=True)
            self.assertEqual(sorted(order), nodes)

    def test_a_tiny_first_entry_decides_the_sign_until_it_is_rounding(self) -> None:
        # On the path b - a - c with weights p and q, a is almost the middle: its entry is about
        # 1 / p. The second eigenvalue is p + q - sqrt(p^2 - p q + q^2), which 60 digits give here.
        def exact(p: int, q: int) -> dict[str, Decimal]:
            with localcontext(prec=60):
                x, y = Decimal(p), Decimal(q)
                value = x + y - (x * x - x * y + y * y).sqrt()
                row = {"a": Decimal(1), "b": x / (x - value), "c": y / (y - value)}
                length = sum((t * t for t in row.values()), Decimal(0)).sqrt()
                return {v: t / length for v, t in row.items()}

        for exponent in range(1, 16):
            for p, q in ((10**exponent, 10**exponent + 1), (10**exponent + 1, 10**exponent)):
                with self.subTest(p=p, q=q):
                    s = cg.from_edges([("a", "b", p), ("a", "c", q)], directed=False)
                    want, got = exact(p, q), alg.fiedler_vector(s, weighted=True)
                    if want["a"] < Decimal("1e-14"):  # as good as 0, so the next entry is positive
                        want = {v: t.copy_sign(t * want["b"]) for v, t in want.items()}
                    for v, t in want.items():
                        self.assertAlmostEqual(got[v], float(t), delta=1e-14)
                    order = sorted(want, key=lambda v: -want[v])
                    self.assertEqual(alg.spectral_ordering(s, weighted=True), order)
                    across = alg.spectral_layout(s, weighted=True)
                    self.assertEqual(sorted(across, key=lambda v: -across[v][0]), order)

    def test_communicability_matches_the_matrix_exponential(self) -> None:
        for s in [gen.petersen_graph(), gen.path_graph(5), *self.cases()[-2:]]:
            nodes, a = dense(s, False)
            for i in range(len(nodes)):
                a[i][i] = 1.0 if s.has_edge(nodes[i], nodes[i]) else 0.0
            e = matrix_exp(a)
            comm = alg.communicability(s)
            sc = alg.subgraph_centrality(s)
            for i, u in enumerate(nodes):
                self.assertAlmostEqual(sc[u], e[i][i], places=8)
                for j, v in enumerate(nodes):
                    self.assertAlmostEqual(comm[u][v], e[i][j], places=8)
            self.assertAlmostEqual(alg.estrada_index(s), sum(e[i][i] for i in range(len(nodes))), places=7)

    def test_tiny_communicability_entries_keep_their_relative_accuracy(self) -> None:
        # Between the ends of a 28-node path exp(A) is about 1 / 27!; the series has only
        # nonnegative terms, so the oracle is accurate entry by entry.
        s = gen.path_graph(28)
        nodes, a = dense(s, False)
        e = matrix_exp(a)
        comm = alg.communicability(s)
        for i, u in enumerate(nodes):
            for j, v in enumerate(nodes):
                self.assertGreater(comm[u][v], 0)
                self.assertAlmostEqual(comm[u][v] / e[i][j], 1.0, places=9)
        self.assertAlmostEqual(comm["0"]["27"] * math.factorial(27), 1.0, places=1)

    def test_resistance_matches_exact_elimination(self) -> None:
        for s in [c for c in self.cases() if c.node_count <= 10]:
            nodes = sorted(s.nodes())
            for weighted in (False, True):
                total = Fraction(0)
                for u, v in itertools.combinations(nodes, 2):
                    want = exact_resistance(s, u, v, weighted)
                    total += want
                    self.assertAlmostEqual(alg.resistance_distance(s, u, v, weighted=weighted), float(want), places=8)
                got = alg.effective_graph_resistance(s, weighted=weighted)
                self.assertAlmostEqual(got / float(total), 1.0, places=9)

    def test_resistance_is_exact_at_every_weight_scale(self) -> None:
        # Large or mixed resistances put the small Laplacian eigenvalues below the rounding
        # error of the large ones; a single 2**44 resistor once came out as 0.
        rng = random.Random(7)
        scales: list[Callable[[int], int]] = [
            lambda w: w * 2**44,
            lambda w: w * 3**30,
            lambda w: rng.choice([1, 7, 2**31, 2**60, 2**63 + 1]),
        ]
        for s in [c for c in self.cases() if c.node_count <= 9][:6]:
            for scale in scales:
                g = cg.Graph(directed=False)
                g.add_nodes(s.nodes())
                g.add_edges([(u, v, scale(w)) for u, v, w in s.edges()])
                t = g.commit("scaled")
                nodes = sorted(t.nodes())
                total = Fraction(0)
                for u, v in itertools.combinations(nodes, 2):
                    want = exact_resistance(t, u, v, True)
                    total += want
                    self.assertAlmostEqual(alg.resistance_distance(t, u, v, weighted=True) / float(want), 1.0, places=9)
                got = alg.effective_graph_resistance(t, weighted=True)
                self.assertAlmostEqual(got / float(total), 1.0, places=9)
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 2**44)
        one = g.commit("one resistor")
        self.assertEqual(alg.resistance_distance(one, "a", "b", weighted=True), 2**44)
        self.assertEqual(alg.effective_graph_resistance(one, weighted=True), 2**44)

    def test_kemeny_constant_matches_an_independent_solver(self) -> None:
        for s in self.cases():
            for weighted in (False, True):
                _, a = dense(s, weighted)
                deg = [sum(row) for row in a]
                h = [[a[i][j] / math.sqrt(deg[i] * deg[j]) for j in range(len(a))] for i in range(len(a))]
                vals = jacobi_eigenvalues(h)
                want = sum(1 / (1 - x) for x in vals[:-1])
                self.assertAlmostEqual(alg.kemeny_constant(s, weighted=weighted), want, places=7)

    def test_kemeny_constant_solves_the_hitting_time_equations(self) -> None:
        # A walk that stays with probability w / (w + 1): the eigenvalue rounds to 1.
        for k in range(64):
            w = 2**k
            s = cg.from_edges([("a", "a", w), ("b", "b", w), ("a", "b", 1)], directed=False)
            self.assertEqual(alg.kemeny_constant(s, weighted=True), (w + 1) / 2)
        rng = random.Random(285)
        for _ in range(40):
            # Two groups of heavy edges and loops, joined by a light edge.
            n = rng.randint(3, 6)
            heavy = [2 ** rng.randint(40, 63) + rng.randint(0, 9) for _ in range(20)]
            edges = [(i, j, rng.choice(heavy)) for i in range(n) for j in range(i, n) if (i < n // 2) == (j < n // 2)]
            edges.append((0, n - 1, rng.randint(1, 5)))
            s = cg.from_edges([(f"v{i}", f"v{j}", w) for i, j, w in edges], directed=False)
            want = hitting_time_constant(n, edges)
            self.assertAlmostEqual(alg.kemeny_constant(s, weighted=True) / float(want), 1.0, places=12)

    def test_light_edges_keep_their_effect_next_to_heavy_ones(self) -> None:
        # a - b - c - d with weights w, 1, w: the second eigenvalue is 2w / (w + 1 + sqrt(w^2 + 1)),
        # the normalized one 1 / (w + 1). The Laplacian's entries w + 1 round to w from 2^53 on.
        for k in range(64):
            w = 2**k
            for order in itertools.permutations("abcd"):
                a, b, c, d = order
                s = cg.from_edges([(a, b, w), (b, c, 1), (c, d, w)], directed=False)
                want = 2 * w / (w + 1 + math.sqrt(float(w) ** 2 + 1))
                got = alg.algebraic_connectivity(s, weighted=True)
                self.assertAlmostEqual(got / want, 1.0, places=13)
                normalized = alg.algebraic_connectivity(s, weighted=True, normalized=True)
                self.assertAlmostEqual(normalized * (w + 1), 1.0, places=13)
                self.assertEqual(alg.laplacian_spectrum(s, weighted=True)[:2], [0.0, got])
                x = alg.fiedler_vector(s, weighted=True)
                self.assertAlmostEqual(math.sqrt(sum(t * t for t in x.values())), 1.0, places=14)
                self.assertAlmostEqual(sum(x.values()), 0.0, places=14)
                quotient = sum(weight * (x[u] - x[v]) ** 2 for u, v, weight in s.edges())
                self.assertAlmostEqual(quotient / want, 1.0, places=11)
                self.assertGreater(x["a"], 0)

    def test_edges_without_weight_do_not_connect_a_weighted_graph(self) -> None:
        bridge = cg.from_edges([("a", "b", 1), ("b", "c", 0), ("c", "d", 1)], directed=False)
        triangle = cg.from_edges([("a", "b", 0), ("b", "c", 0), ("a", "c", 0)], directed=False)
        for s in (bridge, triangle):
            for normalized in (False, True):
                with self.assertRaises(cg.NotConnectedError):
                    alg.fiedler_vector(s, weighted=True, normalized=normalized)
                self.assertEqual(alg.algebraic_connectivity(s, weighted=True, normalized=normalized), 0.0)
                self.assertGreater(alg.algebraic_connectivity(s, normalized=normalized), 0.5)
                self.assertAlmostEqual(sum(t * t for t in alg.fiedler_vector(s, normalized=normalized).values()), 1.0)
        self.assertEqual(alg.laplacian_spectrum(bridge, weighted=True)[:2], [0.0, 0.0])
        self.assertEqual(alg.spectral_ordering(bridge, weighted=True), ["a", "b", "c", "d"])

    def test_closed_walk_counts_beyond_the_float_range(self) -> None:
        # The largest eigenvalue of a clique is n - 1, and exp(711) exceeds the largest float,
        # but the 712 centralities that share it do not.
        def clique(n: int) -> cg.Snapshot:
            g = cg.Graph(directed=False)
            ids = [f"n{i:03}" for i in range(n)]
            g.add_nodes([*ids, "alone"])
            g.add_edges([(u, v, 1) for u, v in itertools.combinations(ids, 2)])
            return g.commit("clique")

        s = clique(712)
        got = alg.subgraph_centrality(s)
        self.assertEqual(got["alone"], 1.0)
        want = math.exp(700) / 712 * math.exp(11)
        for v in ("n000", "n711"):
            self.assertAlmostEqual(got[v] / want, 1.0, places=9)
        if ONE_IN > 1:
            return  # with a counter for every line, each of these takes a minute
        with self.assertRaises(cg.LimitExceededError):
            alg.estrada_index(s)
        with self.assertRaises(cg.LimitExceededError):
            alg.subgraph_centrality(clique(720))

    def test_errors(self) -> None:
        disconnected = gen.empty_graph(3)
        with self.assertRaises(cg.NotConnectedError):
            alg.fiedler_vector(disconnected)
        with self.assertRaises(cg.NotConnectedError):
            alg.resistance_distance(disconnected, "0", "1")
        with self.assertRaises(cg.NotConnectedError):
            alg.kemeny_constant(disconnected)
        self.assertEqual(alg.effective_graph_resistance(disconnected), math.inf)
        with self.assertRaises(cg.InvalidValueError):
            alg.algebraic_connectivity(gen.empty_graph(1))
        with self.assertRaises(cg.GraphKindError):
            alg.laplacian_spectrum(gen.cycle_graph(3, directed=True))
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 0)
        with self.assertRaises(cg.InvalidValueError):
            alg.resistance_distance(g.commit("zero"), "a", "b", weighted=True)
        self.assertEqual(alg.laplacian_spectrum(gen.empty_graph(0)), [])


class TiedNodes(unittest.TestCase):
    """Nodes with the same coordinate in the Fiedler vector follow each other in ID order."""

    def test_small_first_projection(self) -> None:
        w = 2**42
        s = cg.from_edges([("a", "d", w), ("b", "d", 1), ("c", "d", 1)], directed=False)
        x = alg.fiedler_vector(s, weighted=True, normalized=True)
        self.assertAlmostEqual(x["a"], math.sqrt(2 / (w + 2)), places=14)
        for leaf in "bc":
            self.assertAlmostEqual(x[leaf], -math.sqrt(w / (2 * (w + 2))), places=12)
        self.assertAlmostEqual(x["d"], 0, places=14)
        self.assertEqual(alg.spectral_ordering(s, weighted=True, normalized=True), list("adbc"))

    def test_small_first_coordinate_sets_the_sign(self) -> None:
        for w in (2**37, 2**39):
            s = cg.from_edges([("a", "b", w), ("a", "c", w + 1)], directed=False)
            self.assertGreater(alg.fiedler_vector(s, weighted=True)["a"], 0)
            self.assertEqual(alg.spectral_ordering(s, weighted=True), list("cab"))

    def test_ties_keep_the_id_order_under_every_labeling(self) -> None:
        edges = [(0, 1), (1, 3), (1, 4), (2, 3), (2, 4)]
        s = cg.from_edges([(str(u), str(v)) for u, v in edges], directed=False)
        self.assertEqual(alg.spectral_ordering(s), ["0", "1", "3", "4", "2"])
        x = [0.8115, 0.1380, -0.4375, -0.2560, -0.2560]  # by numpy.linalg.eigh; 3 and 4 are twins
        for at in itertools.permutations("vwxyz"):
            s = cg.from_edges([(at[u], at[v]) for u, v in edges], directed=False)
            sign = 1 if x[at.index("v")] > 0 else -1
            want = sorted(range(5), key=lambda i: (-sign * x[i], at[i]))
            self.assertEqual(alg.spectral_ordering(s), [at[i] for i in want])

    def test_relabeling_a_graph_relabels_its_ordering(self) -> None:
        compared = 0
        for s in portable_graphs():
            first, *rest = sorted(s.nodes())
            x = alg.fiedler_vector(s, weighted=True)
            if abs(x[first]) < 1e-9:
                continue  # another node chooses the sign
            compared += 1
            new = {first: first} | dict(zip(rest, reversed(rest), strict=True))
            r = alg.relabel_nodes(s, new)
            y = alg.fiedler_vector(r, weighted=True)
            for v in s.nodes():
                self.assertAlmostEqual(x[v], y[new[v]], places=12)
            want = sorted(r.nodes(), key=lambda v: (-round(y[v], 9), v))
            self.assertEqual(alg.spectral_ordering(r, weighted=True), want)
        self.assertGreater(compared, 30)


def portable_graphs() -> list[cg.Snapshot]:
    """The graphs of tests/wasm/parity.json, which tests/wasm/smoke.mjs builds as well: random
    trees, whose leaves often have twins, with a few more edges."""
    state = 415

    def below(n: int) -> int:
        nonlocal state
        state = (state + 0x9E3779B97F4A7C15) % 2**64
        z = state
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9 % 2**64
        z = (z ^ (z >> 27)) * 0x94D049BB133111EB % 2**64
        return (z ^ (z >> 31)) % n

    out = []
    for _ in range(40):
        n = 4 + below(9)
        edges = {}
        for k in range(1, n + below(n)):
            v = k if k < n else 1 + below(n - 1)
            u = below(v)
            edges[u, v] = 1 + below(9)
        out.append(cg.from_edges([(f"v{u:02}", f"v{v:02}", w) for (u, v), w in edges.items()], directed=False))
    return out


class SameBitsEverywhere(unittest.TestCase):
    """Floating-point results do not depend on the platform's mathematics library. The WebAssembly
    module, which has another one, is checked against the same digests by tests/wasm/smoke.mjs.
    A deliberate change of a method changes its digest: record the one that a failure shows, and
    check that the module agrees."""

    def test_results_have_the_recorded_digests(self) -> None:
        def flat(x: object) -> bytes:
            if isinstance(x, str):
                return x.encode() + b"\0"
            if isinstance(x, (int, float)):
                return struct.pack("<d", x)
            if isinstance(x, dict):
                x = x.items()
            assert isinstance(x, Iterable)
            return b"".join(map(flat, x))

        graphs = portable_graphs()
        for case in json.loads(PARITY.read_text(encoding="utf-8")):
            with self.subTest(case["function"], **case["args"]):
                f = getattr(alg, case["function"])
                digest = hashlib.sha256()
                for s in graphs:
                    digest.update(flat(f(s, **case["args"])))
                self.assertEqual(digest.hexdigest(), case["digest"])


@needs_networkx
class OperatorTests(OracleCase):
    def test_subgraphs_and_ego_graphs_match_networkx(self) -> None:
        for seed in range(6):
            directed = seed % 2 == 1
            s, g = random_pair(seed, 14, 30, directed=directed)
            nodes = sorted(s.nodes())[::2]
            self.assertEqual(
                edge_set(alg.subgraph(s, nodes), weights=True), nx_edge_set(g.subgraph(nodes), weights=True)
            )
            self.assertEqual(sorted(alg.subgraph(s, nodes).nodes()), nodes)
            picked = [(u, v) for u, v, _ in s.edges()[::3]]
            sub = alg.edge_subgraph(s, picked)
            self.assertEqual(edge_set(sub, weights=True), nx_edge_set(g.edge_subgraph(picked), weights=True))
            center = sorted(s.nodes())[seed]
            for radius in (1, 2, 5):
                for undirected in (False, True):
                    for weighted in (False, True):
                        for keep in (True, False):
                            got = alg.ego_graph(
                                s, center, radius, center=keep, undirected=undirected, weighted=weighted
                            )
                            # NetworkX merges opposite arcs in an arbitrary order; chronograph
                            # keeps the smaller weight, so measure in its undirected version.
                            base = nx_of(alg.to_undirected(s)) if directed and undirected and weighted else g
                            ball = nx.ego_graph(
                                base,
                                center,
                                radius,
                                center=keep,
                                undirected=undirected,
                                distance="weight" if weighted else None,
                            )
                            want = g.subgraph(ball.nodes())
                            self.assertEqual(sorted(got.nodes()), sorted(want.nodes()))
                            self.assertEqual(edge_set(got, weights=True), nx_edge_set(want, weights=True))

    def test_unary_operators_match_networkx(self) -> None:
        for seed in range(6):
            directed = seed % 2 == 1
            s, g = random_pair(seed, 10, 20, directed=directed, loops=True)
            self.assertEqual(edge_set(alg.complement(s)), nx_edge_set(nx.complement(g)))
            if directed:
                self.assertEqual(edge_set(alg.reverse(s), weights=True), nx_edge_set(g.reverse(), weights=True))
                for reciprocal in (False, True):
                    got = alg.to_undirected(s, reciprocal=reciprocal)
                    self.assertEqual(edge_set(got), nx_edge_set(g.to_undirected(reciprocal=reciprocal)))
                    for u, v, w in got.edges():
                        weights = [g[a][b]["weight"] for a, b in ((u, v), (v, u)) if g.has_edge(a, b)]
                        self.assertEqual(w, min(weights))
            else:
                self.assertEqual(edge_set(alg.to_directed(s), weights=True), nx_edge_set(g.to_directed(), weights=True))
                for k in (1, 2, 3):
                    self.assertEqual(edge_set(alg.power(s, k)), nx_edge_set(nx.power(nx.Graph(g), k)))
            sep = "|"
            got = alg.line_graph(s, separator=sep)
            want = nx.line_graph(g)
            self.assertEqual(edge_set(got), nx_edge_set(want, lambda e: f"{e[0]}|{e[1]}"))
            self.assertEqual(sorted(got.nodes()), sorted(f"{a}{sep}{b}" for a, b in want.nodes()))

    def test_identity_operators_keep_attributes(self) -> None:
        g = cg.from_edges([("a", "b", 1, {"time": 5, "cost": 0.25}), ("b", "c", 2, {"time": [7, 9]})]).branch()
        g.set_node_attr("a", "type", "start")
        s = g.commit("attributed")
        h = cg.to_networkx(s)
        for t in [
            alg.subgraph(s, s.nodes()),
            alg.edge_subgraph(s, [(u, v) for u, v, _ in s.edges()]),
            alg.ego_graph(s, "a", 5),
            alg.relabel_nodes(s, {}),
            alg.reverse(alg.reverse(s)),
            alg.compose(s, s),
        ]:
            got = cg.to_networkx(t)
            self.assertEqual(sorted(got.nodes(data=True)), sorted(h.nodes(data=True)))
            self.assertEqual(sorted(got.edges(data=True)), sorted(h.edges(data=True)))
            self.assertEqual(alg.earliest_arrival_times(t, "a", 0), {"a": 0, "b": 5, "c": 7})
            self.assertEqual(alg.dijkstra_path_length(t, "a", "b", weight="cost"), 0.25)
        renamed = alg.relabel_nodes(s, {"a": "x"})
        self.assertEqual(renamed.node_attrs("x"), {"type": "start"})
        self.assertEqual(renamed.edge_attrs("x", "b"), {"cost": 0.25, "time": 5})
        self.assertEqual(alg.reverse(s).edge_attrs("b", "a"), {"cost": 0.25, "time": 5})

    def test_binary_operators_match_networkx(self) -> None:
        for seed in range(6):
            directed = seed % 2 == 1
            a, ga = random_pair(seed, 9, 16, directed=directed)
            b, gb = random_pair(seed + 100, 9, 16, directed=directed)
            self.assertEqual(edge_set(alg.compose(a, b), weights=True), nx_edge_set(nx.compose(ga, gb), weights=True))
            got = alg.intersection(a, b)
            self.assertEqual(edge_set(got), nx_edge_set(nx.intersection(ga, gb)))
            self.assertEqual(edge_set(alg.difference(a, b)), nx_edge_set(nx.difference(ga, gb)))
            self.assertEqual(edge_set(alg.symmetric_difference(a, b)), nx_edge_set(nx.symmetric_difference(ga, gb)))
            renamed = alg.relabel_nodes(b, lambda v: "x" + v)
            union = alg.union(a, renamed)
            self.assertEqual(edge_set(union, weights=True), edge_set(a, weights=True) | edge_set(renamed, weights=True))
            disjoint = alg.disjoint_union(a, b)
            self.assertEqual(disjoint.node_count, a.node_count + b.node_count)
            self.assertTrue(alg.is_isomorphic(disjoint, nx_to(nx.disjoint_union(ga, gb), directed)))
            with self.assertRaises(cg.InvalidValueError):
                alg.union(a, b)

    def test_products_match_networkx(self) -> None:
        for directed, loops in ((False, False), (False, True), (True, True)):
            a, ga = random_pair(1, 4, 4, directed=directed, loops=loops)
            b, gb = random_pair(2, 3, 3, directed=directed, loops=loops)
            for ours, theirs in (
                (alg.cartesian_product, nx.cartesian_product),
                (alg.tensor_product, nx.tensor_product),
                (alg.strong_product, nx.strong_product),
                (alg.lexicographic_product, nx.lexicographic_product),
            ):
                got = ours(a, b, separator=":")
                want = theirs(ga, gb)
                self.assertEqual(edge_set(got), nx_edge_set(want, lambda p: f"{p[0]}:{p[1]}"), ours.__name__)
                self.assertEqual(got.node_count, want.number_of_nodes())
        self.assertTrue(
            alg.is_isomorphic(alg.cartesian_product(gen.path_graph(3), gen.path_graph(4)), gen.grid_2d_graph(3, 4))
        )

    def test_equal_ids_need_another_separator(self) -> None:
        products = (alg.cartesian_product, alg.tensor_product, alg.strong_product, alg.lexicographic_product)
        s = cg.from_edges([("a", "a,a")], directed=False)
        for product in products:
            with self.subTest(product.__name__):
                with self.assertRaisesRegex(cg.InvalidValueError, 'separator "," .* "a,a,a"'):
                    product(s, s)
                self.assertEqual(product(s, s, separator="/").nodes(), ["a,a/a", "a,a/a,a", "a/a", "a/a,a"])
        arcs = cg.from_edges([("a", "a|a"), ("a|a", "a")])
        with self.assertRaisesRegex(cg.InvalidValueError, r'separator "\|" .* "a\|a\|a"'):
            alg.line_graph(arcs)
        line = alg.line_graph(arcs, separator="/")
        self.assertEqual(edge_set(line), {("a/a|a", "a|a/a"), ("a|a/a", "a/a|a")})
        # No ID contains this separator, but it overlaps with them.
        first, second = (cg.from_edges([], nodes=nodes) for nodes in (["b", "ba"], ["ay", "y"]))
        self.assertRaises(cg.InvalidValueError, alg.cartesian_product, first, second, separator="aa")

    def test_impossible_products_raise_size_errors(self) -> None:
        # More pairs of nodes than a version holds, or more edges than any memory.
        many = gen.empty_graph(70_000)
        for product in (
            alg.cartesian_product,
            alg.tensor_product,
            alg.strong_product,
            alg.lexicographic_product,
        ):
            with self.assertRaises(cg.LimitExceededError):
                product(many, many)
        # A self-loop joins all nodes of its copy of the second factor.
        loops = cg.from_edges([(str(i), str(i)) for i in range(300)], directed=False)
        for first in (gen.complete_graph(300), loops):
            with self.assertRaises(cg.LimitExceededError):
                alg.lexicographic_product(first, gen.empty_graph(300_000))

    def test_contraction_quotient_and_relabeling(self) -> None:
        for seed in range(4):
            directed = seed % 2 == 1
            s, g = random_pair(seed, 10, 22, directed=directed)
            u, v = sorted(s.nodes())[:2]
            for loops in (True, False):
                got = alg.contracted_nodes(s, u, v, self_loops=loops)
                want = nx.contracted_nodes(g, u, v, self_loops=loops)
                self.assertEqual(edge_set(got), nx_edge_set(want))
            nodes = sorted(s.nodes())
            blocks = [nodes[:3], nodes[3:7], nodes[7:]]
            for weighted in (False, True):
                got = alg.quotient_graph(s, blocks, weighted=weighted)
                want = nx.quotient_graph(
                    g, [set(b) for b in blocks], weight="weight" if weighted else None, relabel=False
                )
                # NetworkX weighs a directed block arc by the arcs in both directions; chronograph
                # by the arcs in its own direction, so weights are compared on undirected graphs.
                self.assertEqual(
                    edge_set(got, weights=not directed),
                    nx_edge_set(want, lambda block: min(block), weights=not directed),
                )
            mapping = {nodes[0]: "zz", nodes[1]: "aa"}
            got = alg.relabel_nodes(s, mapping)
            self.assertEqual(edge_set(got, weights=True), nx_edge_set(nx.relabel_nodes(g, mapping), weights=True))
            with self.assertRaises(cg.InvalidValueError):
                alg.relabel_nodes(s, {nodes[0]: nodes[1]})
            with self.assertRaises(TypeError):
                alg.relabel_nodes(s, {nodes[0]: 3})  # type: ignore[dict-item]
            with self.assertRaisesRegex(cg.NodeNotFoundError, "'missing'"):
                alg.relabel_nodes(s, {nodes[0]: "x", "missing": "y"})

    def test_quotient_names_the_empty_block(self) -> None:
        one, none = gen.empty_graph(1), gen.empty_graph(0)
        for s, blocks, empty in ((one, [["0"], []], 1), (one, [[], ["0"]], 0), (none, [[], []], 0)):
            self.assertTrue(alg.is_partition(s, blocks))
            with self.assertRaisesRegex(cg.InvalidValueError, f"block {empty} is empty"):
                alg.quotient_graph(s, blocks)
        self.assertFalse(alg.is_partition(one, [[]]))
        self.assertEqual(alg.quotient_graph(none, []).node_count, 0)


def nx_to(g: Any, directed: bool) -> cg.Snapshot:
    out = cg.Graph(directed=directed)
    out.add_nodes(sorted(str(v) for v in g.nodes()))
    out.add_edges(sorted((str(u), str(v), d.get("weight", 1)) for u, v, d in g.edges(data=True)))
    return out.commit("from networkx")


Edges = frozenset[tuple[int, int]]


def attachments(near: dict[int, set[int]], m: int, p: Fraction) -> list[tuple[frozenset[int], Fraction]]:
    """The nodes that a new node joins in Holme-Kim growth, every way to choose them with its
    probability. The first node is drawn by degree. Each other one is with probability p a neighbor
    of the node drawn last, and otherwise another drawn node; no node is chosen twice."""
    ways: list[tuple[frozenset[int], int | None, Fraction]] = [(frozenset(), None, Fraction(1))]
    for _ in range(m):
        longer: list[tuple[frozenset[int], int | None, Fraction]] = []
        for joined, drawn, q in ways:
            triangle = near[drawn] - joined if drawn is not None else set()
            by_degree = q * (1 - p) if triangle else q
            longer += [(joined | {v}, drawn, q * p / len(triangle)) for v in triangle]
            degrees = {v: len(near[v]) for v in near if v not in joined}
            longer += [(joined | {v}, v, by_degree * d / sum(degrees.values())) for v, d in degrees.items()]
        ways = [way for way in longer if way[2]]
    return [(joined, q) for joined, _, q in ways]


def growth_by_degree(n: int, m: int, p: float) -> dict[Edges, Fraction]:
    """The probability of every graph that Holme-Kim growth can give (Barabasi-Albert for p = 0),
    starting with node m joined to the nodes 0 to m - 1."""
    graphs: dict[Edges, Fraction] = {frozenset((i, m) for i in range(m)): Fraction(1)}
    for new in range(m + 1, n):
        grown: dict[Edges, Fraction] = {}
        for edges, probability in graphs.items():
            near = {v: {a + b - v for a, b in edges if v in (a, b)} for v in range(new)}
            for joined, q in attachments(near, m, Fraction(p)):
                graph = edges | {(v, new) for v in joined}
                grown[graph] = grown.get(graph, Fraction(0)) + probability * q
        graphs = grown
    return graphs


def regular_graphs(d: int, n: int) -> dict[Edges, Fraction]:
    """The uniform distribution on the d-regular graphs with nodes 0 to n - 1."""
    found = [
        frozenset(edges)
        for edges in itertools.combinations(itertools.combinations(range(n), 2), n * d // 2)
        if all(sum(v in edge for edge in edges) == d for v in range(n))
    ]
    return {edges: Fraction(1, len(found)) for edges in found}


class RandomGeneratorDistributions(unittest.TestCase):
    def check(self, make: Callable[..., cg.Snapshot], args: tuple[float, ...], want: dict[Edges, Fraction]) -> None:
        """Pearson's chi-square test on the graphs of 20 seeds for each graph that is possible."""
        self.assertEqual(sum(want.values()), 1)
        seeds = 20 * len(want)
        counts = dict.fromkeys(want, 0)
        for seed in range(seeds):
            edges = [sorted((int(u), int(v))) for u, v, _ in make(*args, seed=seed).edges()]
            counts[frozenset((u, v) for u, v in edges)] += 1
        # Rare graphs share a cell, so that every cell expects at least five.
        rare = {graph for graph, p in want.items() if p * seeds < 5}
        cells = [(counts[graph], float(p * seeds)) for graph, p in want.items() if graph not in rare]
        if rare:
            expected = sum((want[graph] for graph in rare), Fraction(0)) * seeds
            cells.append((sum(counts[graph] for graph in rare), float(expected)))
        chi_square = sum((got - expected) ** 2 / expected for got, expected in cells)
        freedom = len(cells) - 1
        self.assertLess(chi_square, freedom + 4 * math.sqrt(2 * freedom), args)

    def test_growth_by_degree(self) -> None:
        for args in ((6, 2, 0.0), (6, 3, 0.0), (6, 2, 0.5), (6, 3, 0.5), (6, 3, 1.0), (7, 2, 0.25)):
            self.check(gen.powerlaw_cluster_graph, args, growth_by_degree(*args))

    def test_regular_graphs(self) -> None:
        for args in ((1, 6), (2, 6), (3, 6), (2, 7), (4, 7)):
            self.check(gen.random_regular_graph, args, regular_graphs(*args))


@needs_networkx
class GeneratorTests(OracleCase):
    def test_deterministic_generators_match_networkx(self) -> None:
        cases = [
            (gen.empty_graph(4), nx.empty_graph(4)),
            (gen.complete_graph(5), nx.complete_graph(5)),
            (gen.complete_graph(4, directed=True), nx.complete_graph(4, create_using=nx.DiGraph)),
            (gen.cycle_graph(1), nx.cycle_graph(1)),
            (gen.cycle_graph(2, directed=True), nx.cycle_graph(2, create_using=nx.DiGraph)),
            (gen.cycle_graph(7), nx.cycle_graph(7)),
            (gen.path_graph(5, directed=True), nx.path_graph(5, create_using=nx.DiGraph)),
            (gen.star_graph(4), nx.star_graph(4)),
            (gen.wheel_graph(1), nx.wheel_graph(1)),
            (gen.wheel_graph(2), nx.wheel_graph(2)),
            (gen.wheel_graph(6), nx.wheel_graph(6)),
            (gen.complete_bipartite_graph(2, 3), nx.complete_bipartite_graph(2, 3)),
            (gen.complete_multipartite_graph(2, 3, 1), nx.complete_multipartite_graph(2, 3, 1)),
            (gen.turan_graph(7, 3), nx.turan_graph(7, 3)),
            (gen.circulant_graph(6, [1, 2]), nx.circulant_graph(6, [1, 2])),
            (gen.circulant_graph(4, [0, 4]), nx.circulant_graph(4, [0, 4])),
            *(
                (gen.circulant_graph(n, offsets), nx.circulant_graph(n, offsets))
                for n in (0, 1, 3, 6)
                for offsets in (
                    [-1],
                    [1, -1],
                    [-2, 1],
                    [-n],
                    [n, -2 * n],
                    [-n - 1],
                    [2**64 - 1],
                    [-(2**64)],
                    [2**128],
                    [-(2**128)],
                )
            ),
            (gen.ladder_graph(4), nx.ladder_graph(4)),
            (gen.circular_ladder_graph(4), nx.circular_ladder_graph(4)),
            (gen.barbell_graph(4, 2), nx.barbell_graph(4, 2)),
            (gen.barbell_graph(3, 0), nx.barbell_graph(3, 0)),
            (gen.lollipop_graph(4, 3), nx.lollipop_graph(4, 3)),
            (gen.balanced_tree(2, 3), nx.balanced_tree(2, 3)),
            (gen.balanced_tree(0, 3), nx.balanced_tree(0, 3)),
            (gen.full_rary_tree(3, 11), nx.full_rary_tree(3, 11)),
            (gen.binomial_tree(4), nx.binomial_tree(4)),
            (gen.caveman_graph(3, 3), nx.caveman_graph(3, 3)),
            (gen.connected_caveman_graph(4, 3), nx.connected_caveman_graph(4, 3)),
            (gen.florentine_families_graph(), nx.florentine_families_graph()),
            (gen.petersen_graph(), nx.petersen_graph()),
            (gen.krackhardt_kite_graph(), nx.krackhardt_kite_graph()),
        ]
        for ours, theirs in cases:
            self.assertEqual(ours.directed, theirs.is_directed())
            self.assertEqual(sorted(ours.nodes()), sorted(str(v) for v in theirs.nodes()))
            self.assertEqual(edge_set(ours), nx_edge_set(theirs))
        grid = gen.grid_2d_graph(3, 4)
        self.assertEqual(edge_set(grid), nx_edge_set(nx.grid_2d_graph(3, 4), lambda p: f"{p[0]},{p[1]}"))
        cube = gen.hypercube_graph(4)
        self.assertTrue(alg.is_isomorphic(cube, nx_to(nx.hypercube_graph(4), False)))

    def test_datasets_match_networkx(self) -> None:
        karate = nx.karate_club_graph()
        name = str
        self.assertEqual(edge_set(gen.karate_club_graph()), nx_edge_set(karate, name))
        self.assertEqual(
            edge_set(gen.karate_club_graph(weighted=True), weights=True), nx_edge_set(karate, name, weights=True)
        )
        self.assertEqual(
            gen.karate_club_mr_hi(), sorted(str(v) for v, d in karate.nodes(data=True) if d["club"] == "Mr. Hi")
        )

    def test_random_generators_have_their_defining_properties(self) -> None:
        for seed in range(5):
            s = gen.gnm_random_graph(30, 70, seed=seed)
            self.assertEqual((s.node_count, s.edge_count), (30, 70))
            dense_graph = gen.gnm_random_graph(12, 60, seed=seed, directed=True)
            self.assertEqual(dense_graph.edge_count, 60)
            self.assertEqual(gen.gnm_random_graph(10, 45, seed=seed).edge_count, 45)
            for d, n in ((3, 20), (0, 5), (19, 40), (36, 40), (37, 40), (38, 40), (39, 40)):
                r = gen.random_regular_graph(d, n, seed=seed)
                self.assertEqual({r.out_degree(v) for v in r.nodes()}, {d})
                self.assertEqual((r.node_count, r.edge_count), (n, n * d // 2))
            tree = gen.random_labeled_tree(25, seed=seed)
            self.assertTrue(alg.is_tree(tree))
            ba = gen.barabasi_albert_graph(40, 3, seed=seed)
            self.assertEqual(ba.edge_count, 3 * (40 - 3))
            # Every new node gets m edges (in NetworkX fewer when a triangle reached the node that
            # an attachment draws).
            for p in (0.0, 0.5, 1.0):
                hk = gen.powerlaw_cluster_graph(40, 3, p, seed=seed)
                self.assertEqual(hk.edge_count, 3 * (40 - 3))
                self.assertTrue(alg.is_connected(hk))
            ws = gen.watts_strogatz_graph(30, 4, 0.3, seed=seed)
            self.assertEqual(ws.edge_count, 30 * 2)
            nws = gen.newman_watts_strogatz_graph(30, 4, 0.3, seed=seed)
            self.assertGreaterEqual(nws.edge_count, 30 * 2)
            self.assertTrue(alg.is_connected(nws))
            geo = gen.random_geometric_graph(50, 0.2, seed=seed)
            self.assertEqual(geo.node_count, 50)
            self.assertEqual(gen.random_geometric_graph(20, 2.0, seed=seed).edge_count, 190)
            self.assertEqual(gen.random_geometric_graph(20, 0.0, seed=seed).edge_count, 0)
        self.assertEqual(gen.watts_strogatz_graph(20, 4, 0.0).edge_count, 40)
        self.assertTrue(alg.is_isomorphic(gen.watts_strogatz_graph(12, 2, 0.0), gen.cycle_graph(12)))
        self.assertTrue(alg.is_isomorphic(gen.newman_watts_strogatz_graph(12, 2, 0.0), gen.cycle_graph(12)))

    def test_seeded_generators_are_reproducible(self) -> None:
        def same(a: cg.Snapshot, b: cg.Snapshot) -> bool:
            return a.content_digest() == b.content_digest()

        self.assertTrue(same(gen.gnp_random_graph(80, 0.1, seed=3), gen.gnp_random_graph(80, 0.1, seed=3)))
        self.assertFalse(same(gen.gnp_random_graph(80, 0.1, seed=3), gen.gnp_random_graph(80, 0.1, seed=4)))
        self.assertTrue(
            same(
                gen.stochastic_block_model([5, 6], [[0.5, 0.1], [0.1, 0.5]], seed=1),
                gen.stochastic_block_model([5, 6], [[0.5, 0.1], [0.1, 0.5]], seed=1),
            )
        )

    def test_gnp_and_block_models(self) -> None:
        self.assertEqual(gen.gnp_random_graph(10, 1.0).edge_count, 45)
        self.assertEqual(gen.gnp_random_graph(10, 1.0, directed=True).edge_count, 90)
        self.assertEqual(gen.gnp_random_graph(10, 0.0).edge_count, 0)
        counts = [gen.gnp_random_graph(200, 0.05, seed=seed).edge_count for seed in range(5)]
        expected = 0.05 * 200 * 199 / 2
        for c in counts:
            self.assertLess(abs(c - expected), 5 * math.sqrt(expected))
        sbm = gen.stochastic_block_model([4, 5, 3], [[1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]])
        blocks = [range(0, 4), range(4, 9), range(9, 12)]
        block_of = {str(v): i for i, b in enumerate(blocks) for v in b}
        for u, v, _ in sbm.edges():
            self.assertIn((block_of[u], block_of[v]), {(0, 0), (1, 1), (0, 2), (2, 0)})
        self.assertEqual(sbm.edge_count, 6 + 10 + 4 * 3)
        directed = gen.stochastic_block_model([3, 2], [[1.0, 1.0], [0.0, 1.0]], directed=True)
        self.assertEqual(directed.edge_count, 6 + 6 + 2)
        pp = gen.planted_partition_graph(3, 4, 1.0, 0.0)
        self.assertEqual(alg.number_connected_components(pp), 3)
        big = gen.stochastic_block_model([300, 300], [[0.02, 0.001], [0.001, 0.02]], seed=5)
        self.assertEqual(big.node_count, 600)

    def test_impossible_sizes_raise_size_errors(self) -> None:
        # These once wrapped to empty graphs or raised a Rust panic while reserving memory.
        calls: list[Callable[[], object]] = [
            lambda: gen.complete_bipartite_graph(1, 2**64 - 1),
            lambda: gen.stochastic_block_model([2**64 - 1, 1], [[0, 0], [0, 0]]),
            lambda: gen.empty_graph(2**63),
            lambda: gen.empty_graph(2**32 - 1),
            lambda: gen.random_tournament(2**31),
            lambda: gen.complete_graph(2**31),
            lambda: gen.star_graph(2**64 - 1),
        ]
        for call in calls:
            with self.assertRaises(cg.LimitExceededError):
                call()
        self.assertEqual(gen.complete_bipartite_graph(1, 2).node_count, 3)

    def test_degree_sequences(self) -> None:
        rng = random.Random(2)
        for _ in range(500):
            seq = [rng.randint(0, 7) for _ in range(rng.randint(0, 9))]
            self.assertEqual(gen.is_graphical(seq), nx.is_graphical(seq), seq)
            if gen.is_graphical(seq):
                s = gen.havel_hakimi_graph(seq)
                self.assertEqual(sorted(s.out_degree(str(i)) for i in range(len(seq))), sorted(seq))
            else:
                with self.assertRaises(cg.InvalidValueError):
                    gen.havel_hakimi_graph(seq)
        # Equal degrees are taken in the order of the numbers. NetworkX has other edges.
        s = gen.havel_hakimi_graph([1, 1, 1, 1, 2])
        self.assertEqual([s.out_degree(str(i)) for i in range(5)], [1, 1, 1, 1, 2])
        self.assertEqual(s.edges(), [("0", "4", 1), ("1", "4", 1), ("2", "3", 1)])
        self.assertEqual(set(nx.havel_hakimi_graph([1, 1, 1, 1, 2]).edges()), {(0, 1), (2, 4), (3, 4)})
        self.assertEqual(gen.havel_hakimi_graph([0, 1, 1]).edges(), [("1", "2", 1)])
        self.assertEqual(set(nx.havel_hakimi_graph([0, 1, 1]).edges()), {(0, 1)})
        self.assertFalse(gen.is_graphical([-1, 1]))
        with self.assertRaises(cg.InvalidValueError):
            gen.havel_hakimi_graph([2, -1])

    def test_invalid_parameters(self) -> None:
        calls: list[Callable[[], object]] = [
            lambda: gen.gnp_random_graph(5, 1.5),
            lambda: gen.gnm_random_graph(4, 7),
            lambda: gen.barabasi_albert_graph(3, 3),
            lambda: gen.random_regular_graph(3, 5),
            lambda: gen.watts_strogatz_graph(4, 5, 0.1),
            lambda: gen.turan_graph(3, 4),
            lambda: gen.barbell_graph(1, 2),
            lambda: gen.circular_ladder_graph(1),
            lambda: gen.stochastic_block_model([2, 2], [[0.5, 0.1], [0.2, 0.5]]),
            lambda: gen.stochastic_block_model([2, 2], [[0.5]]),
            lambda: gen.random_geometric_graph(5, -1.0),
        ]
        for call in calls:
            with self.assertRaises(cg.InvalidValueError):
                call()

    def test_trees_and_cubes_beyond_one_version_raise_the_size_error(self) -> None:
        calls: list[Callable[[], object]] = [
            lambda: gen.balanced_tree(2, 31),
            lambda: gen.balanced_tree(1, 2**32 - 2),
            lambda: gen.balanced_tree(10, 100),
            lambda: gen.full_rary_tree(2, 2**32 - 1),
            lambda: gen.binomial_tree(32),
            lambda: gen.hypercube_graph(64),
        ]
        for call in calls:
            with self.assertRaises(cg.LimitExceededError):
                call()


class CommunityErrorTests(unittest.TestCase):
    def test_argument_validation(self) -> None:
        s = gen.karate_club_graph()
        with self.assertRaises(cg.InvalidValueError):
            alg.modularity(s, [["0"]])
        with self.assertRaises(cg.NodeNotFoundError):
            alg.modularity(s, [["missing"]])
        with self.assertRaises(TypeError):
            alg.modularity(s, "0")
        with self.assertRaises(cg.InvalidValueError):
            alg.k_clique_communities(s, 1)
        with self.assertRaises(cg.GraphKindError):
            alg.label_propagation_communities(gen.cycle_graph(3, directed=True))
        with self.assertRaises(cg.InvalidValueError):
            alg.kernighan_lin_bisection(s, (["0"], ["1"]))
        with self.assertRaises(TypeError):
            alg.kernighan_lin_bisection(s, (["0"],))  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            alg.weisfeiler_lehman_graph_hash(s, iterations=0)
        with self.assertRaises(cg.InvalidValueError):
            alg.weisfeiler_lehman_graph_hash(s, digest_size=65)
        with self.assertRaises(cg.InvalidValueError):
            alg.weisfeiler_lehman_graph_hash(s, node_labels={"0": "a"})
        self.assertTrue(math.isnan(alg.modularity(gen.empty_graph(2), [["0", "1"]])))
        with self.assertRaises(cg.GraphKindError):
            alg.is_isomorphic(gen.cycle_graph(3), gen.cycle_graph(3, directed=True))


class Name(str):
    def __eq__(self, other: object) -> bool:
        return self is other

    __hash__ = str.__hash__


class MappingArgumentTests(unittest.TestCase):
    def test_duplicate_node_keys(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c")], directed=False)
        for a, other in (("a", Name("a")), (Name("a"), "a")):
            values = {a: 1, other: 2, "b": 2, "c": 3}
            for call in (
                alg.attribute_assortativity_coefficient,
                alg.is_proper_coloring,
                alg.max_weight_clique,
                alg.sweep_cut,
                alg.harmonic_function,
                alg.local_and_global_consistency,
            ):
                with self.subTest(call=call.__name__), self.assertRaises(cg.InvalidValueError):
                    call(s, values)
            for key in ("personalization", "nstart", "dangling"):
                with self.assertRaises(cg.InvalidValueError):
                    alg.personalized_pagerank(s, **{key: values})  # type: ignore[arg-type]
            with self.assertRaises(cg.InvalidValueError):
                alg.min_cost_flow(s, {a: -1, other: -1, "b": 2})
            with self.assertRaises(cg.InvalidValueError):
                alg.relabel_nodes(s, {a: "b", other: "c"})
            with self.assertRaises(cg.InvalidValueError):
                alg.weisfeiler_lehman_graph_hash(s, node_labels=values)
            with self.assertRaises(cg.InvalidValueError):
                alg.is_matching(s, {a: "b", other: "b"})

    def test_numeric_keys_cannot_change_the_measurement_type(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c")], directed=False)
        pair = [("a", 1), (Name("a"), 2.5)]
        for order in (pair, pair[::-1]):
            with self.assertRaises(cg.InvalidValueError):
                alg.numeric_assortativity_coefficient(s, dict(order, b=2, c=3))
        self.assertAlmostEqual(alg.numeric_assortativity_coefficient(s, {"a": 2.5, "b": 2, "c": 3}), -9 / 11)

    def test_integer_differences_on_each_axis(self) -> None:
        edge = cg.from_edges([("a", "b")], directed=False)
        arcs = cg.from_edges([("a", "c"), ("b", "d")], directed=True)
        for n in (10**400, 2**2200):
            self.assertEqual(alg.numeric_assortativity_coefficient(edge, {"a": n, "b": n + 1}), -1.0)
            self.assertEqual(alg.numeric_assortativity_coefficient(arcs, {"a": 0, "b": 1, "c": 0, "d": n}), 1.0)
            with self.assertRaises(cg.LimitExceededError):
                alg.numeric_assortativity_coefficient(edge, {"a": n, "b": 1.0})

    def test_duplicate_layer_keys(self) -> None:
        class Layer(int):
            def __eq__(self, other: object) -> bool:
                return self is other

            __hash__ = int.__hash__

        s = cg.from_edges([("a", "c"), ("b", "c")], directed=False)
        layers = [(0, ["a"]), (Layer(0), ["b"]), (1, ["c"])]
        for order in (layers, layers[::-1]):
            with self.assertRaises(cg.InvalidValueError):
                alg.multipartite_layout(s, dict(order))

    def test_matching_mappings(self) -> None:
        s = cg.from_edges([("a", "b")], directed=False)
        for pairs in ({"a": "b"}, {"a": "b", "b": "a"}):
            m = MappingProxyType(pairs)
            self.assertTrue(alg.is_matching(s, m))
            self.assertTrue(alg.is_maximal_matching(s, m))
            self.assertTrue(alg.is_perfect_matching(s, m))
            self.assertEqual(alg.bipartite_vertex_cover(s, m), alg.bipartite_vertex_cover(s, [("a", "b")]))
        path = cg.from_edges([("a", "b"), ("b", "c")], directed=False)
        self.assertFalse(alg.is_matching(path, MappingProxyType({"a": "b", "b": "c"})))

    def test_label_nodes_and_values_are_text(self) -> None:
        result = cg.LabelPropagationResult({Name("a"): Name("x"), Name("b"): Name("x")}, 1, True)
        self.assertEqual(result.communities(), [["a", "b"]])
        self.assertEqual(result.label(Name("a")), "x")
        with self.assertRaises(cg.NodeNotFoundError):
            result.label("missing")
        with self.assertRaises(cg.InvalidValueError):
            cg.LabelPropagationResult({Name("a"): "x", "a": "y"}, 1, True)

    def test_read_only_mappings_act_as_dicts(self) -> None:
        # The stubs take any Mapping; a read-only proxy must give the dict's result.
        s = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("c", "d", 3), ("a", "d", 1)], directed=True)
        values = {"a": 1.0, "b": 2.0, "c": 5.0, "d": 3.0}
        labels = {"a": "x", "b": "y", "c": "x", "d": "y"}
        coloring = {"a": 0, "b": 1, "c": 0, "d": 1}
        layers = {0: ["a", "c"], 1: ["b"], 2: ["d"]}
        demand = {"a": -2, "d": 2}
        capacity = {("a", "b"): 1, ("a", "d"): 1, ("b", "c"): 1, ("c", "d"): 1}
        calls: list[tuple[Callable[..., object], tuple[Any, ...]]] = [
            (alg.numeric_assortativity_coefficient, (values,)),
            (alg.attribute_assortativity_coefficient, (labels,)),
            (alg.is_proper_coloring, (coloring,)),
            (alg.is_proper_coloring, ({"a": 0, "b": 0},)),
            (alg.multipartite_layout, (layers,)),
            (alg.min_cost_flow, (demand,)),
            (alg.min_cost_flow, (demand, capacity)),
        ]
        for f, args in calls:
            want = f(s, *args)
            got = f(s, *(MappingProxyType(a) for a in args))
            self.assertEqual(repr(got), repr(want), f.__name__)
        self.assertEqual(alg.min_cost_flow(s, MappingProxyType(demand), MappingProxyType(capacity))[0], 2 + 1 + 3 + 1)
        not_mappings: list[Callable[..., object]] = [
            alg.numeric_assortativity_coefficient,
            alg.is_proper_coloring,
            alg.multipartite_layout,
            lambda s, labels: alg.weisfeiler_lehman_graph_hash(s, node_labels=labels),
            lambda s, labels: alg.weisfeiler_lehman_subgraph_hashes(s, node_labels=labels),
        ]
        for f in not_mappings:
            for wrong in ([("a", 1)], [], 0, "a"):
                with self.assertRaisesRegex(TypeError, " must be a mapping"):
                    f(s, wrong)


class IterableArgumentTests(unittest.TestCase):
    def test_iterable_arguments_are_consumed_once(self) -> None:
        # The stubs take any Iterable: one-shot iterators give the list result, and an
        # exception raised while iterating propagates.
        def same(a: cg.Snapshot, b: cg.Snapshot) -> None:
            self.assertEqual((sorted(a.nodes()), sorted(a.edges())), (sorted(b.nodes()), sorted(b.edges())))

        same(gen.circulant_graph(7, iter([1, 3])), gen.circulant_graph(7, [1, 3]))
        same(gen.circulant_graph(7, (o for o in (1, 3))), gen.circulant_graph(7, [1, 3]))
        p = [[0.9, 0.1], [0.1, 0.8]]
        want = gen.stochastic_block_model([3, 4], p, seed=5)
        same(gen.stochastic_block_model(iter([3, 4]), iter([iter(row) for row in p]), seed=5), want)
        same(gen.stochastic_block_model((3, 4), (tuple(row) for row in p), seed=5), want)
        same(gen.havel_hakimi_graph(iter([2, 2, 2])), gen.havel_hakimi_graph([2, 2, 2]))
        self.assertTrue(gen.is_graphical(d for d in [1, 1]))
        self.assertFalse(gen.is_graphical(iter([1, -1])))

        def failing() -> Iterator[int]:
            yield 1
            raise LookupError("mid-iteration")

        for call in (
            lambda: gen.circulant_graph(5, failing()),
            lambda: gen.stochastic_block_model(failing(), [[0.5]]),
            lambda: gen.stochastic_block_model([1], [failing()]),
            lambda: gen.havel_hakimi_graph(failing()),
            lambda: gen.is_graphical(failing()),
        ):
            with self.assertRaisesRegex(LookupError, "mid-iteration"):
                call()
        with self.assertRaises(TypeError):
            gen.is_graphical(3)  # type: ignore[arg-type]


if __name__ == "__main__":
    unittest.main()
