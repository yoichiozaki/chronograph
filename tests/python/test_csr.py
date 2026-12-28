"""Versions as arrays: ``to_csr``."""

from __future__ import annotations

import math
import os
import pickle
import random
import unittest
from importlib.util import find_spec
from typing import Any

import chronograph as cg
from chronograph import algorithms

REQUIRE_SCIPY = os.environ.get("CHRONOGRAPH_REQUIRE_SCIPY") == "1"


def entries(csr: cg.CsrArrays) -> list[tuple[str, str, int | float]]:
    """Every entry as (node of the row, other node, weight), as the class describes the arrays."""
    rows = (range(csr.indptr[i], csr.indptr[i + 1]) for i in range(len(csr.nodes)))
    return [(csr.nodes[i], csr.nodes[csr.indices[at]], csr.weights[at]) for i, row in enumerate(rows) for at in row]


def random_version(seed: int, *, directed: bool, multigraph: bool = False) -> cg.Snapshot:
    rng = random.Random(seed)
    nodes = [f"n{i}" for i in range(rng.randrange(1, 14))] + ["é", "Z", "😀"]
    edges = [(rng.choice(nodes), rng.choice(nodes), rng.randrange(2**64)) for _ in range(rng.randrange(40))]
    if not multigraph:
        pairs = {(u, v) if directed or u <= v else (v, u): (u, v, w) for u, v, w in edges}
        edges = [*pairs.values()]
    return cg.from_edges(edges, directed=directed, nodes=nodes, multigraph=multigraph)


class Arrays(unittest.TestCase):
    def test_the_rows_are_the_edges(self) -> None:
        for seed in range(60):
            directed, multigraph = seed % 2 == 0, seed % 3 == 0
            s = random_version(seed, directed=directed, multigraph=multigraph)
            edges = s.edges()  # one per pair also in a multigraph, with the smallest weight
            both = edges if directed else [*edges, *((v, u, w) for u, v, w in edges if u != v)]
            for reverse in (False, True):
                csr = cg.to_csr(s, reverse=reverse)
                expected = sorted((v, u, w) for u, v, w in both) if reverse else sorted(both)
                self.assertEqual(entries(csr), expected, (seed, reverse))
                self.assertEqual([*csr.nodes], s.nodes())
                self.assertEqual([csr.nodes[i] for i in csr.rows], [u for u, _, _ in expected])
                self.assertEqual([csr.index(node) for node in csr.nodes], [*range(len(csr.nodes))])
                self.assertEqual((csr.directed, csr.reverse), (directed, reverse))

    def test_the_arrays_are_plain_memory(self) -> None:
        s = cg.from_edges([("a", "b", 2**64 - 1), ("a", "c", 0), ("c", "b", 7)])
        csr = cg.to_csr(s)
        arrays = {"indptr": ("q", 8), "indices": ("i", 4), "weights": ("Q", 8), "rows": ("i", 4)}
        for name, (kind, size) in arrays.items():
            array: memoryview = getattr(csr, name)
            self.assertEqual((array.format, array.itemsize, array.ndim, array.readonly), (kind, size, 1, True))
        self.assertEqual(csr.indptr.tolist(), [0, 2, 2, 3])
        self.assertEqual(csr.indices.tolist(), [1, 2, 1])
        self.assertEqual(csr.weights.tolist(), [2**64 - 1, 0, 7])
        self.assertEqual(csr.rows.tolist(), [0, 0, 2])
        self.assertIs(csr.rows, csr.rows)
        self.assertEqual(repr(csr), "CsrArrays(3 nodes, 3 entries, directed)")
        self.assertEqual(repr(cg.to_csr(cg.Graph(directed=False).commit(), reverse=True)), EMPTY)

    def test_values_of_an_attribute(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes("abc")
        g.add_edge("c", "a", 3, {"km": 2.5})
        g.add_edge("a", "b", 4, {"km": 7})
        g.add_edge("b", "c", 2**63 + 1)  # its own weight, rounded
        s = g.commit()
        forward, reverse = cg.to_csr(s, weight="km"), cg.to_csr(s, weight="km", reverse=True)
        self.assertEqual((forward.weights.format, forward.weights.itemsize), ("d", 8))
        self.assertEqual(entries(forward), [("a", "b", 7.0), ("b", "c", 2.0**63), ("c", "a", 2.5)])
        self.assertEqual(entries(reverse), [("a", "c", 2.5), ("b", "a", 7.0), ("c", "b", 2.0**63)])
        for value in ("far", math.nan, True):
            g.set_edge_attr("a", "b", "km", value)
            with self.assertRaises(cg.InvalidValueError):
                cg.to_csr(g.commit(), weight="km")

    def test_values_of_an_attribute_are_those_of_the_edges(self) -> None:
        for seed in range(20):
            s = random_version(seed, directed=seed % 2 == 0)
            work = s.branch()
            rng = random.Random(seed)
            for u, v, _ in s.edges():
                if rng.random() < 0.7:
                    work.set_edge_attr(u, v, "x", rng.choice([rng.random(), rng.randrange(9), math.inf]))
            s = work.commit()
            value: dict[tuple[str, str], Any] = {(u, v): attrs.get("x", w) for u, v, w, attrs in s.edges(data=True)}
            for reverse in (False, True):
                for u, v, x in entries(cg.to_csr(s, weight="x", reverse=reverse)):
                    edge = (v, u) if reverse else (u, v)
                    self.assertEqual(x, float(value[edge] if edge in value else value[edge[::-1]]))

    def test_a_missing_node(self) -> None:
        csr = cg.to_csr(cg.from_edges([("a", "c")]))
        for node in ("", "b", "d"):
            with self.assertRaises(cg.NodeNotFoundError) as caught:
                csr.index(node)
            self.assertEqual(caught.exception.node, node)

    def test_a_pickle_has_the_same_arrays(self) -> None:
        csr = cg.to_csr(random_version(5, directed=True), weight="x", reverse=True)
        back = pickle.loads(pickle.dumps(csr))
        self.assertEqual((back.nodes, back.directed, back.reverse), (csr.nodes, True, True))
        self.assertEqual((back.weights.format, entries(back)), ("d", entries(csr)))


EMPTY = "CsrArrays(0 nodes, 0 entries, undirected, reverse)"


@unittest.skipIf(find_spec("scipy") is None and not REQUIRE_SCIPY, "scipy is not installed")
class SciPy(unittest.TestCase):
    def test_the_matrix_is_the_adjacency(self) -> None:
        from scipy.sparse import csgraph

        s = cg.from_edges([("a", "b", 2), ("b", "c", 3), ("a", "c", 9), ("d", "a", 1)])
        csr = cg.to_csr(s)
        matrix: Any = csr.to_scipy()
        self.assertEqual(matrix.toarray().tolist(), [[0, 2, 9, 0], [0, 0, 3, 0], [0, 0, 0, 0], [1, 0, 0, 0]])
        self.assertEqual((matrix.dtype.name, csr.to_scipy(float).dtype.name), ("uint64", "float64"))
        distances = csgraph.dijkstra(matrix, indices=csr.index("a"))
        self.assertEqual(distances.tolist(), [0, 2, 5, math.inf])
        self.assertEqual(cg.to_csr(s, reverse=True).to_scipy().toarray().tolist(), matrix.T.toarray().tolist())
        matrix.data[:] = 1  # the caller's own, also for SciPy's functions that write in place
        self.assertEqual(csr.weights.tolist(), [2, 9, 3, 1])

    def test_its_algorithms_agree_with_the_library(self) -> None:
        from scipy.sparse import csgraph

        rng = random.Random(3)
        edges = {(f"{rng.randrange(60)}", f"{rng.randrange(60)}"): rng.randrange(1, 9) for _ in range(200)}
        s = cg.from_edges([(u, v, w) for (u, v), w in edges.items()])
        csr = cg.to_csr(s)
        distances = csgraph.dijkstra(csr.to_scipy(), indices=csr.index(csr.nodes[0]))
        found = {node: d for node, d in zip(csr.nodes, distances.tolist(), strict=True) if d < math.inf}
        self.assertEqual(found, cg.sssp(s, csr.nodes[0]).distances())
        count, _ = csgraph.connected_components(csr.to_scipy(), connection="strong")
        self.assertEqual(count, len(cg.strongly_connected_components(s)))
        self.assertEqual(
            algorithms.number_weakly_connected_components(s), csgraph.connected_components(csr.to_scipy())[0]
        )


if __name__ == "__main__":
    unittest.main()
