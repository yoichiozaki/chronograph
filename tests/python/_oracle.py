"""Shared helpers of the algorithm-library tests (not a test module).

Random graphs are built twice: as a NetworkX graph whose nodes and edges are inserted in sorted
order, so that NetworkX visits neighbors in the same (ID) order as chronograph, and as a
chronograph snapshot converted from it. NetworkX serves as an independent oracle; tests that
need it are skipped when it is not installed unless ``CHRONOGRAPH_REQUIRE_NETWORKX=1``.
"""

from __future__ import annotations

import itertools
import math
import os
import random
import unittest
from collections.abc import Iterable, Sequence
from typing import Any

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"

__all__ = [
    "REQUIRE_NETWORKX",
    "OracleCase",
    "build",
    "connected_pair",
    "groups",
    "names",
    "needs_networkx",
    "nx",
    "nx_weight",
    "path_cost",
    "random_pair",
]

needs_networkx = unittest.skipUnless(nx is not None or REQUIRE_NETWORKX, "networkx is not installed")


def names(n: int) -> list[str]:
    return [f"n{i:02}" for i in range(n)]


def build(directed: bool, nodes: Iterable[str], edges: Iterable[tuple[str, str, int]]) -> tuple[cg.Snapshot, Any]:
    """The same graph as a snapshot and as a NetworkX graph with sorted insertion order."""
    g = nx.DiGraph() if directed else nx.Graph()
    g.add_nodes_from(sorted(nodes))
    canon = []
    for u, v, w in edges:
        if not directed and v < u:
            u, v = v, u
        canon.append((u, v, w))
    for u, v, w in sorted(canon):
        g.add_edge(u, v, weight=w)
    return cg.from_networkx(g), g


def random_pair(
    seed: int,
    n: int,
    m: int,
    *,
    directed: bool,
    wmin: int = 1,
    wmax: int = 9,
    loops: bool = False,
) -> tuple[cg.Snapshot, Any]:
    rng = random.Random(seed)
    nodes = names(n)
    seen: set[tuple[str, str]] = set()
    edges: list[tuple[str, str, int]] = []
    attempts = 0
    while len(edges) < m and attempts < 50 * m + 100:
        attempts += 1
        u, v = rng.choice(nodes), rng.choice(nodes)
        if u == v and not loops:
            continue
        key = (u, v) if directed else (min(u, v), max(u, v))
        if key in seen:
            continue
        seen.add(key)
        edges.append((u, v, rng.randint(wmin, wmax)))
    return build(directed, nodes, edges)


def connected_pair(seed: int, n: int, extra: int, *, directed: bool, wmax: int = 9) -> tuple[cg.Snapshot, Any]:
    """A connected (strongly connected if directed) random graph: a random spanning cycle plus
    ``extra`` random edges."""
    rng = random.Random(seed)
    nodes = names(n)
    order = nodes[:]
    rng.shuffle(order)
    seen: set[tuple[str, str]] = set()
    edges: list[tuple[str, str, int]] = []

    def add(u: str, v: str) -> None:
        key = (u, v) if directed else (min(u, v), max(u, v))
        if u != v and key not in seen:
            seen.add(key)
            edges.append((u, v, rng.randint(1, wmax)))

    for i in range(n):
        add(order[i], order[(i + 1) % n])
    for _ in range(extra):
        add(rng.choice(nodes), rng.choice(nodes))
    return build(directed, nodes, edges)


def nx_weight(weighted: bool) -> str | None:
    return "weight" if weighted else None


def path_cost(g: Any, path: Sequence[str], weighted: bool) -> int:
    total = 0
    for u, v in itertools.pairwise(path):
        assert g.has_edge(u, v), (u, v)
        total += g[u][v]["weight"] if weighted else 1
    return total


def groups(items: Iterable[Iterable[str]]) -> list[list[str]]:
    return sorted(sorted(c) for c in items)


class OracleCase(unittest.TestCase):
    def setUp(self) -> None:
        if nx is None:
            self.fail("networkx is required (CHRONOGRAPH_REQUIRE_NETWORKX=1) but not installed")

    def assertClose(self, got: dict[Any, float], want: dict[Any, float], tol: float = 1e-9) -> None:
        self.assertEqual(set(got), set(want))
        for k in want:
            a, b = got[k], want[k]
            if math.isnan(b):
                self.assertTrue(math.isnan(a), (k, a, b))
            else:
                self.assertTrue(math.isclose(a, b, rel_tol=tol, abs_tol=tol), (k, a, b))
